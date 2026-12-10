package org.andruna.server;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;

/**
 * Host test of {@link PackageChanges}: a change that ends the app is told at
 * once, others are gathered and told together after Android's delays, and an
 * immediate one drops the gathered ones of its package. Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class PackageChangesTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    public static void main(String[] args) throws Exception {
        check(PackageChanges.delay(0) == 10_000, "10 s at the start");
        check(PackageChanges.delay(60_000) == 10_000, "10 s in the first minute");
        check(PackageChanges.delay(60_001) == 1_000, "1 s after it");

        List<String> told = Collections.synchronizedList(new ArrayList<>());
        long[] now = {0};
        PackageChanges c = new PackageChanges(
                (pkg, names, dontKill) -> told.add(pkg + names + dontKill), () -> now[0]);
        c.changed(Map.of("a.b", List.of("a.b.X")), Map.of());
        check(told.equals(List.of("a.b[a.b.X]false")), "at once: " + told);
        told.clear();

        // Gathered: several calls, one broadcast per package, each name once.
        c.changed(Map.of(), Map.of("a.b", List.of("a.b.X")));
        c.changed(Map.of(), Map.of("a.b", List.of("a.b.Y", "a.b.X")));
        c.changed(Map.of(), Map.of("c.d", List.of("c.d.Z")));
        check(told.isEmpty(), "gathered, not told yet: " + told);
        c.sendPending();
        check(told.equals(List.of("a.b[a.b.X, a.b.Y]true", "c.d[c.d.Z]true")),
                "told together: " + told);
        told.clear();
        c.sendPending();
        check(told.isEmpty(), "nothing twice: " + told);

        // An immediate change purges the package's gathered ones.
        c.changed(Map.of(), Map.of("a.b", List.of("a.b.X"), "c.d", List.of("c.d.Z")));
        c.changed(Map.of("a.b", List.of("a.b.Y")), Map.of());
        c.sendPending();
        check(told.equals(List.of("a.b[a.b.Y]false", "c.d[c.d.Z]true")), "purged: " + told);
        told.clear();
        c.changed(Map.of(), Map.of("a.b", List.of("a.b.X")));
        c.forgetPackage("a.b");
        c.sendPending();
        check(told.isEmpty(), "uninstalled: " + told);

        // The timer itself, with the delay of a system server that runs a while.
        now[0] = 61_000;
        PackageChanges timed = new PackageChanges(
                (pkg, names, dontKill) -> told.add(pkg), new java.util.function.LongSupplier() {
                    private boolean mStarted;

                    @Override
                    public long getAsLong() {
                        boolean first = !mStarted;
                        mStarted = true;
                        return first ? 0 : 61_000;
                    }
                });
        long t = System.nanoTime();
        timed.changed(Map.of(), Map.of("a.b", List.of("a.b.X")));
        while (told.isEmpty() && System.nanoTime() - t < 5_000_000_000L) {
            Thread.sleep(10);
        }
        long ms = (System.nanoTime() - t) / 1_000_000;
        check(told.size() == 1 && ms >= 950, "told by the timer after " + ms + " ms: " + told);

        if (sFailures > 0) {
            System.out.println(sFailures + " failure(s)");
            System.exit(1);
        }
        System.out.println("PackageChangesTest: ok");
    }
}
