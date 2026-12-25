package org.andruna.server;

import java.util.Map;

/** Host tests of {@link OpenOperations}. */
public final class OpenOperationsTest {
    private static int sFailures;

    private static void check(Object got, Object want, String what) {
        if (!want.equals(got)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", want " + want);
        }
    }

    public static void main(String[] args) {
        OpenOperations<String> o = new OpenOperations<>();
        check(o.died(1), Map.of(), "a process without operations");
        o.begun(1, 10, "a");
        o.begun(1, 11, "a");
        o.begun(1, -12, "a");
        o.begun(2, 20, "b");
        o.ended(1, 11);
        o.ended(1, 11);
        o.ended(2, 10);
        check(o.died(1), Map.of(10L, "a", -12L, "a"), "what the process left");
        check(o.died(1), Map.of(), "once");
        // Its objects are collected later.
        o.ended(1, 10);
        check(o.died(2), Map.of(20L, "b"), "another process keeps its own");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("OpenOperationsTest: ok");
    }
}
