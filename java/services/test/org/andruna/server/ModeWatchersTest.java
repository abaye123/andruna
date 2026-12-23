package org.andruna.server;

import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.stream.Collectors;

/** Host test of {@link ModeWatchers}; exits 1 on a failure. */
public final class ModeWatchersTest {
    private static final int OVERLAY = 1;
    private static final int MICROPHONE = 2;
    /** Has the mode of {@link #MICROPHONE}. */
    private static final int HOTWORD = 3;
    private static final int OPS = 5;

    private static final int NONE = ModeWatchers.NONE;
    private static final int FOREGROUND = 4;

    private static final Map<String, Integer> UIDS = new HashMap<>(Map.of("a", 10100, "b", 10101));
    private static final Map<String, Integer> SET = new HashMap<>();
    private static final Map<String, Boolean> IN_USE = new HashMap<>();

    private static int sFailures;

    private static void check(Object got, Object want, String what) {
        if (!Objects.equals(got, want)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", not " + want);
        }
    }

    private static ModeWatchers<String> watchers() {
        SET.clear();
        IN_USE.clear();
        return new ModeWatchers<>(OPS, op -> op == HOTWORD ? MICROPHONE : op,
                new ModeWatchers.Modes() {
            @Override
            public int uid(String p) {
                return UIDS.getOrDefault(p, -1);
            }

            @Override
            public int set(int op, String p) {
                return SET.getOrDefault(p + op, 1);
            }

            @Override
            public int now(int op, String p) {
                int m = set(op, p);
                return m != FOREGROUND ? m : IN_USE.getOrDefault(p, false) ? 0 : 1;
            }
        });
    }

    private static String changed(ModeWatchers<String> w, String p) {
        List<ModeWatchers.Call<String>> calls = w.changed(p);
        return calls.stream().map(Object::toString).sorted().collect(Collectors.joining(" "));
    }

    public static void main(String[] args) {
        ModeWatchers<String> w = watchers();
        check(changed(w, "a"), "", "nobody watches");
        check(w.add("op", 10100, false, OVERLAY, null, 0, List.of("a")), true, "new");
        check(changed(w, "a"), "", "nothing changed");
        SET.put("a" + OVERLAY, 0);
        SET.put("a" + MICROPHONE, 0);
        check(changed(w, "a"), "op:1:a", "its op");
        check(changed(w, "a"), "", "told once");
        SET.put("b" + OVERLAY, 0);
        check(changed(w, "b"), "", "another app's");
        check(w.add("op", 10100, false, MICROPHONE, null, 0, List.of("a")), false, "known");
        SET.put("a" + MICROPHONE, 1);
        check(changed(w, "a"), "op:1:a", "told with its first op, as on Android");
        check(w.remove("op"), true, "it watched");
        check(w.remove("op"), false, "it no longer does");
        SET.put("a" + OVERLAY, 1);
        check(changed(w, "a"), "", "after it stopped");

        // A package, all its ops, and of every app for one that may.
        w = watchers();
        w.add("package", 10100, false, NONE, "a", 0, List.of("a"));
        w.add("switched", 10100, false, HOTWORD, null, ModeWatchers.ON_SWITCHED_OP, List.of("a"));
        w.add("system", 1000, true, HOTWORD, null, 0, List.of("a", "b"));
        w.add("stranger", 10102, false, NONE, "a", 0, List.of());
        SET.put("a" + MICROPHONE, 0);
        check(changed(w, "a"), "package:2:a package:3:a switched:2:a system:3:a", "all ops");
        SET.put("b" + MICROPHONE, 0);
        check(changed(w, "b"), "system:3:b", "another app's, for the system");

        // The foreground.
        w = watchers();
        SET.put("a" + MICROPHONE, FOREGROUND);
        w.add("set", 10100, false, MICROPHONE, "a", 0, List.of("a"));
        w.add("now", 10100, false, MICROPHONE, null, ModeWatchers.FOREGROUND_CHANGES,
                List.of("a"));
        w.add("package", 10100, false, NONE, "a", ModeWatchers.FOREGROUND_CHANGES, List.of("a"));
        IN_USE.put("a", true);
        check(changed(w, "a"), "now:2:a", "the app came to the foreground");
        IN_USE.put("a", false);
        check(changed(w, "a"), "now:2:a", "and went");
        SET.put("a" + MICROPHONE, 1);
        check(changed(w, "a"), "now:2:a package:2:a package:3:a set:2:a", "the permission went");

        // Uninstalled and installed again: nothing to compare with.
        UIDS.remove("a");
        check(changed(w, "a"), "", "uninstalled");
        UIDS.put("a", 10100);
        SET.put("a" + MICROPHONE, 0);
        check(changed(w, "a"), "", "installed again");
        SET.put("a" + MICROPHONE, 1);
        check(changed(w, "a").isEmpty(), false, "and changed");

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("ModeWatchersTest ok");
    }
}
