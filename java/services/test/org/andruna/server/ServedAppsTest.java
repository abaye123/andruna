package org.andruna.server;

import java.util.Set;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;

/** Host test of {@link ServedApps}; exits 1 on a failure. */
public final class ServedAppsTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static volatile Set<String> sInProgress = Set.of();

    public static void main(String[] args) throws InterruptedException {
        LinkedBlockingQueue<String> told = new LinkedBlockingQueue<>();
        ServedApps apps = new ServedApps(() -> sInProgress, told::add, 50, 5);

        // Served once, nothing in progress: told once.
        apps.served("a");
        check("a".equals(told.poll(10, TimeUnit.SECONDS)), "a served app is told");
        check(told.poll(300, TimeUnit.MILLISECONDS) == null, "told once");

        // An op in progress: told again until it ends.
        sInProgress = Set.of("b");
        apps.served("b");
        for (int i = 0; i < 4; i++) {
            check("b".equals(told.poll(10, TimeUnit.SECONDS)), "renewal " + i);
        }
        sInProgress = Set.of();
        Thread.sleep(300);
        told.clear();
        check(told.poll(300, TimeUnit.MILLISECONDS) == null, "quiet after the end");

        // And it wakes again.
        apps.served("c");
        check("c".equals(told.poll(10, TimeUnit.SECONDS)), "told after a quiet time");

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("ServedAppsTest: ok");
    }
}
