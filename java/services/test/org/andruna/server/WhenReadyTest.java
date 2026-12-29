package org.andruna.server;

import java.io.FileNotFoundException;
import java.io.IOException;

/** Host tests of {@link WhenReady}. */
public final class WhenReadyTest {
    private static int sFailures;
    private static int sAsked;
    private static long sSlept;

    private static void check(Object got, Object want, String what) {
        if (!want.equals(got)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", want " + want);
        }
    }

    /** What comes of a file that is ready after {@code waits} questions. */
    private static String after(int waits, IOException end) {
        sAsked = 0;
        sSlept = 0;
        try {
            return WhenReady.ask(() -> {
                if (sAsked++ < waits) {
                    throw new WhenReady.NotReadyException("not yet");
                }
                if (end != null) {
                    throw end;
                }
                return "file";
            }, ms -> sSlept += ms);
        } catch (IOException e) {
            return e.getMessage();
        }
    }

    public static void main(String[] args) {
        check(after(0, null) + sAsked + " " + sSlept, "file1 0", "ready at once");
        // Longer than one call to sysd may take (15 s).
        check(after(600, null) + sAsked + " " + sSlept, "file601 60000", "a long video");
        check(after(3, new FileNotFoundException("gone")) + sAsked, "gone4", "sysd gave up");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("WhenReadyTest: ok");
    }
}
