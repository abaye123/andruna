package org.andruna.server;

import java.util.Set;

/** Host test of ActivityOrder: which surface an activity's window gets. */
public final class ActivityOrderTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    private static ActivityOrder<String> order(boolean overAnother) {
        return new ActivityOrder<>(overAnother, Set.of(), Set.of());
    }

    public static void main(String[] args) {
        check(order(false).mayTakeMain(false), "the only activity");
        check(!order(true).mayTakeMain(false), "the one below may be shown later");
        check(!order(true).mayTakeMain(true), "above one that is shown");
        check(!order(false).mayTakeMain(true), "above one that finishes and is still shown");

        // Over the main surface and between two others, several times.
        int above = ActivityOrder.STEP;
        for (int i = 0; i < 9; i++) {
            int z = ActivityOrder.between(0, above);
            check(z > 0 && z < above, z + " below " + above);
            above = z;
        }
        int z = ActivityOrder.between(ActivityOrder.STEP, 2 * ActivityOrder.STEP);
        check(z > ActivityOrder.STEP && z < 2 * ActivityOrder.STEP, "between: " + z);
        check(ActivityOrder.between(0, 1) == 1, "sysd takes no z order below 1");
        System.out.println("ActivityOrderTest: ok");
    }
}
