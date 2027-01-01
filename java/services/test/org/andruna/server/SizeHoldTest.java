package org.andruna.server;

/**
 * Host test of {@link SizeHold}: which activities keep their size, and the
 * word the window is told. Run by {@code python java/services/build.py
 * --test}; exits 1 on a failure.
 */
public final class SizeHoldTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    public static void main(String[] args) {
        check(SizeHold.wanted(true, true, false, 0), "locked");
        check(SizeHold.wanted(true, true, false, 0x0080 | 0x0400), "orientation and screenSize");
        check(!SizeHold.wanted(true, true, false, 0x0d80), "takes every size change itself");
        check(!SizeHold.wanted(true, true, true, 0), "says it supports size changes");
        check(!SizeHold.wanted(true, false, false, 0), "not locked");
        check(!SizeHold.wanted(false, true, false, 0), "not resizeable: a fixed size already");

        check(SizeHold.word(7, null, 0, 0, 0).equals("7"), "first");
        check(SizeHold.word(7, "-", 0, 0, 0).equals("7"), "after one that keeps none");
        check(SizeHold.word(7, "7", 540, 864, 240).equals("7"), "the same again");
        check(SizeHold.word(7, "7:540x864@240", 513, 912, 240).equals("7:540x864@240"),
                "the same again, after it took another size");
        check(SizeHold.word(7, "8", 540, 864, 240).equals("7:540x864@240"), "it comes back");
        check(SizeHold.word(7, "77:1x1@160", 540, 864, 240).equals("7:540x864@240"),
                "another id that begins like it");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("SizeHoldTest passed");
    }
}
