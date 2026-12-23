package org.andruna.server;

import java.util.HashMap;
import java.util.Map;
import java.util.function.Consumer;

/**
 * Host test of WhileInUse: who may use the camera, the microphone and the
 * location, by what the process shows, its foreground services and its
 * clients, and how long that lasts when it ends.
 */
public final class WhileInUseTest {
    private static final int L = WhileInUse.LOCATION;
    private static final int C = WhileInUse.CAMERA;
    private static final int M = WhileInUse.MICROPHONE;
    private static final int MUSIC = 1 << 1;
    private static final int LOCATION = 1 << 3;
    private static final int CAMERA = 1 << 6;
    private static final int MICROPHONE = 1 << 7;

    private static void same(Object got, Object want, String what) {
        if (!String.valueOf(got).equals(String.valueOf(want))) {
            throw new AssertionError(what + ": " + got + ", not " + want);
        }
    }

    private static ProcessRanking.Facts facts(Consumer<ProcessRanking.Facts> set) {
        ProcessRanking.Facts f = new ProcessRanking.Facts();
        set.accept(f);
        return f;
    }

    private static ProcessRanking.Facts shows(int state) {
        return facts(f -> f.activities = state);
    }

    private static ProcessRanking.Facts service(int uses) {
        return facts(f -> {
            f.foregroundService = true;
            f.serviceUses = uses;
        });
    }

    private static ProcessRanking.Facts clientOf(int pid, boolean passes) {
        return facts(f -> f.clients.add(new ProcessRanking.Client(pid, false, passes)));
    }

    private static int due(ProcessRanking.Facts f) {
        return WhileInUse.due(Map.of(1, f)).get(1);
    }

    private static void own() {
        same(due(shows(ProcessRanking.TOP)), WhileInUse.ALL, "focused");
        same(due(shows(ProcessRanking.IMPORTANT_FOREGROUND)), WhileInUse.ALL, "paused, in sight");
        same(due(shows(ProcessRanking.CACHED_ACTIVITY)), 0, "minimized");
        same(due(facts(f -> { })), 0, "nothing");
        same(due(facts(f -> {
            f.window = true;
            f.service = true;
            f.working = true;
            f.audible = true;
            f.foregroundService = true;
        })), 0, "whatever else it does");
        same(due(service(M)), M, "a microphone service");
        // Several apps: each its own.
        same(new java.util.TreeMap<>(WhileInUse.due(Map.of(1, shows(ProcessRanking.TOP),
                2, service(M), 3, facts(f -> { })))), "{1=7, 2=4, 3=0}", "three apps");
        same(WhileInUse.due(Map.of()), "{}", "no app");
    }

    private static void types() {
        same(WhileInUse.ofService(MICROPHONE, 34), M, "microphone");
        same(WhileInUse.ofService(CAMERA | LOCATION, 34), C | L, "camera and location");
        same(WhileInUse.ofService(MUSIC, 34), 0, "music");
        same(WhileInUse.ofService(0, 30), 0, "no type from API 30 on");
        same(WhileInUse.ofService(0, 29), C | M, "no type before it");
        same(WhileInUse.ofService(LOCATION, 29), C | M | L, "location before it");
    }

    private static void clients() {
        Map<Integer, ProcessRanking.Facts> m = new HashMap<>();
        m.put(1, clientOf(2, true));
        m.put(2, shows(ProcessRanking.TOP));
        same(WhileInUse.due(m).get(1), WhileInUse.ALL, "bound with the capabilities");
        m.put(1, clientOf(2, false));
        same(WhileInUse.due(m).get(1), 0, "bound without them");
        // Through another one, and two bound to each other.
        m.put(1, clientOf(3, true));
        m.put(3, clientOf(4, true));
        m.get(3).clients.add(new ProcessRanking.Client(1, false, true));
        m.put(4, service(L));
        same(WhileInUse.due(m).get(1), L, "a chain");
        m.put(4, service(0));
        same(WhileInUse.due(m).get(1), 0, "a circle gives itself nothing");
        m.put(1, clientOf(99, true));
        same(WhileInUse.due(m).get(1), 0, "a client that ended");
    }

    private static void settling() {
        WhileInUse w = new WhileInUse();
        same(w.of(1), 0, "an unknown process");
        w.update(Map.of(1, WhileInUse.ALL, 2, 0), 1000);
        same(w.of(1) + " " + w.of(2), "7 0", "gained at once");
        same(w.next(), WhileInUse.NEVER, "nothing to come");
        // The window closes: a little longer, then gone.
        w.update(Map.of(1, 0, 2, 0), 2000);
        same(w.of(1) + " " + w.next(), "7 7000", "settling");
        w.update(Map.of(1, 0, 2, 0), 6999);
        same(w.of(1) + " " + w.next(), "7 7000", "not put off by another look");
        w.update(Map.of(1, 0, 2, 0), 7000);
        same(w.of(1) + " " + w.next(), "0 " + WhileInUse.NEVER, "gone");
        // Its microphone service came up in between: only that stays.
        w.update(Map.of(1, WhileInUse.ALL), 10_000);
        w.update(Map.of(1, 0), 11_000);
        w.update(Map.of(1, M), 12_000);
        same(w.of(1), 7, "still all");
        w.update(Map.of(1, M), 16_000);
        same(w.of(1), M, "the service's");
        // Back in sight before the time: no gap, and none later.
        w.update(Map.of(1, WhileInUse.ALL), 17_000);
        w.update(Map.of(1, M), 18_000);
        w.update(Map.of(1, WhileInUse.ALL), 19_000);
        same(w.of(1) + " " + w.next(), "7 " + WhileInUse.NEVER, "back");
        // Ended: nothing is left for another process of that id.
        w.update(Map.of(), 20_000);
        w.update(Map.of(1, 0), 20_001);
        same(w.of(1), 0, "another process of the same id");
    }

    private static void during() {
        boolean[] may = {true};
        int[] asked = {0};
        same(WhileInUse.during(() -> may[0], () -> "here"), "here", "in use");
        same(WhileInUse.during(() -> may[0], () -> {
            may[0] = false;
            return "here";
        }), null, "left while it was looked for");
        same(WhileInUse.during(() -> may[0], () -> ++asked[0]), null, "not in use");
        same(asked[0], 0, "not even looked for");
    }

    public static void main(String[] args) {
        own();
        during();
        types();
        clients();
        settling();
        same(WhileInUse.words(0), "-", "none in words");
        same(WhileInUse.words(M), "microphone", "one in words");
        same(WhileInUse.words(WhileInUse.ALL), "location,camera,microphone", "all in words");
        System.out.println("WhileInUseTest: ok");
    }
}
