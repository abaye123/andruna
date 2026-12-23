package org.andruna.server;

import java.util.ArrayList;
import java.util.List;

/** Host test of SecureWindows: what sysd is told, and when. */
public final class SecureWindowsTest {
    private static void check(List<String> lines, String... expected) {
        if (!lines.equals(List.of(expected))) {
            throw new AssertionError(lines + ", expected " + List.of(expected));
        }
        lines.clear();
    }

    public static void main(String[] args) {
        List<String> lines = new ArrayList<>();
        SecureWindows s = new SecureWindows(lines::add);
        Object activity = new Object();
        Object dialog = new Object();
        Object other = new Object();

        // The first window tells, also that nothing is secure; no repeats.
        s.set("a.b", activity, false);
        s.set("a.b", activity, false);
        check(lines, "secure a.b 0");

        // Secure while any window is; two secure windows need two ends.
        s.set("a.b", activity, true);
        s.set("a.b", dialog, true);
        s.set("a.b", activity, false);
        check(lines, "secure a.b 1");
        s.remove("a.b", dialog);
        s.remove("a.b", dialog);
        check(lines, "secure a.b 0");

        // Another package is its own; a first window may be secure.
        s.set("c.d", other, true);
        s.remove("a.b", activity);
        check(lines, "secure c.d 1");
        s.remove("c.d", other);
        check(lines, "secure c.d 0");

        // A process that ended is told of again only as a new one, and what is
        // left of its windows says nothing any more.
        s.set("g.h g.h 7", activity, true);
        s.ended("g.h g.h 7");
        s.remove("g.h g.h 7", activity);
        s.set("g.h g.h 8", other, false);
        check(lines, "secure g.h g.h 7 1", "secure g.h g.h 8 0");

        // A window of no known package, and one never added.
        s.set(null, activity, true);
        s.remove(null, activity);
        s.remove("e.f", activity);
        check(lines);
        System.out.println("SecureWindowsTest: ok");
    }
}
