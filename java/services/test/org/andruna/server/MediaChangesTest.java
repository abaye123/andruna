package org.andruna.server;

import java.io.IOException;
import java.util.ArrayList;
import java.util.List;

/** {@link MediaChanges}: several items, and what the user allowed. */
public final class MediaChangesTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    public static void main(String[] args) {
        // One that fails, in whatever way, does not keep the others.
        List<String> failed = new ArrayList<>();
        List<Integer> done = MediaChanges.each(List.of(1, 2, 3, 4, 5), i -> {
            if (i == 2) {
                throw new SecurityException("refused");
            }
            if (i == 4) {
                throw new IOException("in use");
            }
        }, (i, e) -> failed.add(i + " " + e.getMessage()));
        check(done.equals(List.of(1, 3, 5)), "the others: " + done);
        check(failed.equals(List.of("2 refused", "4 in use")), "told: " + failed);
        check(MediaChanges.each(List.<Integer>of(), i -> { }, (i, e) -> { }).isEmpty(), "none");
        try {
            MediaChanges.each(List.of(1), i -> {
                throw new SecurityException("refused");
            }, (i, e) -> {
                throw new IllegalStateException(e);
            });
            throw new AssertionError("not ended");
        } catch (IllegalStateException e) {
            // As it should.
        }

        MediaChanges.Allowed a = new MediaChanges.Allowed();
        int first = a.process(10_001);
        check(a.add(10_001, first, List.of(1L, 2L)) && a.add(10_001, first, List.of(3L)), "added");
        check(a.has(10_001, 1) && a.has(10_001, 3) && !a.has(10_001, 4) && !a.has(10_002, 1),
                "for this app and these items");
        // The process ends while the user is still asked.
        a.ended(10_001);
        check(!a.has(10_001, 1), "ended with the process");
        check(!a.add(10_001, first, List.of(1L)) && !a.has(10_001, 1), "not for the next one");
        check(a.add(10_001, a.process(10_001), List.of(5L)) && a.has(10_001, 5), "which asks");
        a.ended(10_002);
        check(a.has(10_001, 5), "another app's end");
        System.out.println("MediaChangesTest: ok");
    }
}
