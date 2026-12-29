package org.andruna.server;

import java.util.Arrays;
import java.util.List;

/** Host test of ContentTrigger. */
public final class ContentTriggerTest {
    private static final long NEVER = Long.MAX_VALUE;

    private static void same(Object got, Object want, String what) {
        if (want == null ? got != null : !want.equals(got)) {
            throw new AssertionError(what + ": " + got + ", expected " + want);
        }
    }

    public static void main(String[] args) {
        ContentTrigger<String> t = new ContentTrigger<>(1_000, 2_500);
        same(t.due(), NEVER, "nothing changed");
        t.changed(100, "a/1", "a");
        same(t.due(), 1_100L, "the update delay");
        t.changed(900, "a/1", "a");
        t.changed(1_800, "a/2", "a");
        same(t.due(), 2_600L, "a change starts the pause again, up to the maximum delay");
        t.changed(3_000, "a/3", "a");
        same(t.due(), 2_600L, "a job that may run does not wait again");
        t.started();
        same(t.due(), NEVER, "the run took the changes");
        same(t.toldUris(), Arrays.asList("a/1", "a/2", "a/3"), "each once");
        same(t.toldAuthorities(), List.of("a"), "authorities");

        // While it runs, then the app schedules it again.
        t.changed(3_100, "a/4", "a");
        same(t.toldUris().size(), 3, "the run is told what it started with");
        ContentTrigger<String> next = new ContentTrigger<>(1_000, 2_500);
        next.replaces(t, 3_200);
        same(next.due(), 3_200L, "a change during the run is not missed");
        next.started();
        same(next.toldUris(), List.of("a/4"), "only the one not told");
        ContentTrigger<String> idle = new ContentTrigger<>(1_000, 2_500);
        idle.replaces(next, 3_300);
        same(idle.due(), NEVER, "nothing changed since: no loop");

        // A run that has to be repeated is told all of it again.
        next.changed(3_400, "b/1", "b");
        next.again(3_500);
        same(next.due(), 3_500L, "again");
        next.started();
        same(next.toldUris(), Arrays.asList("a/4", "b/1"), "told and new");

        // A deadline without a change.
        idle.started();
        same(idle.toldUris(), null, "no URIs");
        same(idle.toldAuthorities(), null, "no authorities");

        // Many changes: at once, and no more URIs than are reported.
        ContentTrigger<Integer> many = new ContentTrigger<>(-1, -1);
        many.changed(0, 0, "c");
        same(many.due(), 10_000L, "the default delay");
        for (int i = 1; i < 60; i++) {
            many.changed(i, i, "c");
        }
        same(many.due(), (long) ContentTrigger.URGENT_URIS - 1, "urgent");
        many.started();
        same(many.toldUris().size(), ContentTrigger.MAX_URIS, "reported");
        same(new ContentTriggerTest.Short().due, 500L, "the shortest delay");
        System.out.println("ContentTriggerTest: ok");
    }

    private static final class Short {
        final long due;

        Short() {
            ContentTrigger<String> t = new ContentTrigger<>(0, 0);
            t.changed(0, "a", "a");
            due = t.due();
        }
    }
}
