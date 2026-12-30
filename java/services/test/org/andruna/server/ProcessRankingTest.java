package org.andruna.server;

import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Consumer;

/**
 * Host test of ProcessRanking: the state of a process from what it shows
 * and runs and from its clients, and which processes end, when and in what
 * order.
 */
public final class ProcessRankingTest {
    private static final long MIN = 60_000;

    private static void same(Object got, Object want, String what) {
        if (!String.valueOf(got).equals(String.valueOf(want))) {
            throw new AssertionError(what + ": " + got + ", not " + want);
        }
    }

    private static ProcessRanking.Facts facts(Consumer<ProcessRanking.Facts> set) {
        ProcessRanking.Facts f = new ProcessRanking.Facts();
        set.accept(f);
        return f;
    }

    private static void own(String what, int want, Consumer<ProcessRanking.Facts> set) {
        same(ProcessRanking.states(Map.of(1, facts(set))).get(1), want, what);
    }

    /** The state of a process with nothing but a client in {@code client}'s facts. */
    private static void bound(String what, int want, boolean waives,
            Consumer<ProcessRanking.Facts> client) {
        Map<Integer, ProcessRanking.Facts> m = new HashMap<>();
        m.put(1, facts(f -> f.clients.add(new ProcessRanking.Client(2, waives))));
        m.put(2, facts(client));
        same(ProcessRanking.states(m).get(1), want, what);
    }

    private static void states() {
        own("nothing", ProcessRanking.CACHED_EMPTY, f -> { });
        own("focused", ProcessRanking.TOP, f -> {
            f.activities = ProcessRanking.TOP;
            f.window = true;
        });
        own("minimized", ProcessRanking.LAST_ACTIVITY, f -> {
            f.activities = ProcessRanking.CACHED_ACTIVITY;
            f.window = true;
        });
        own("window without an activity yet", ProcessRanking.LAST_ACTIVITY,
                f -> f.window = true);
        own("stopped activity, no window", ProcessRanking.CACHED_ACTIVITY,
                f -> f.activities = ProcessRanking.CACHED_ACTIVITY);
        own("started service", ProcessRanking.SERVICE, f -> f.service = true);
        own("receiver", ProcessRanking.RECEIVER, f -> f.working = true);
        own("foreground service", ProcessRanking.FOREGROUND_SERVICE, f -> {
            f.service = true;
            f.foregroundService = true;
        });
        own("heard", ProcessRanking.TRANSIENT_BACKGROUND, f -> f.audible = true);
        own("minimized player", ProcessRanking.FOREGROUND_SERVICE, f -> {
            f.window = true;
            f.foregroundService = true;
        });

        Consumer<ProcessRanking.Facts> top = f -> f.activities = ProcessRanking.TOP;
        bound("bound by the focused app", ProcessRanking.BOUND_TOP, false, top);
        bound("bound without priority", ProcessRanking.CACHED_EMPTY, true, top);
        bound("bound by a visible app", ProcessRanking.IMPORTANT_FOREGROUND, false,
                f -> f.activities = ProcessRanking.IMPORTANT_FOREGROUND);
        bound("bound by a player", ProcessRanking.BOUND_FOREGROUND_SERVICE, false,
                f -> f.foregroundService = true);
        bound("bound by a service", ProcessRanking.SERVICE, false, f -> f.service = true);
        bound("bound by a receiver", ProcessRanking.SERVICE, false, f -> f.working = true);
        bound("bound by a minimized app", ProcessRanking.SERVICE, false, f -> f.window = true);
        bound("bound by a cached app", ProcessRanking.CACHED_EMPTY, false, f -> { });

        // Through another process, and round in a circle.
        Map<Integer, ProcessRanking.Facts> chain = new HashMap<>();
        chain.put(1, facts(f -> f.clients.add(new ProcessRanking.Client(2, false))));
        chain.put(2, facts(f -> {
            f.clients.add(new ProcessRanking.Client(3, false));
            f.clients.add(new ProcessRanking.Client(1, false));
        }));
        chain.put(3, facts(top));
        same(ProcessRanking.states(chain).get(1), ProcessRanking.BOUND_TOP, "a chain");
        chain.remove(3);
        same(ProcessRanking.states(chain).get(1), ProcessRanking.CACHED_EMPTY,
                "two that only hold each other");
    }

    private static void limits() {
        ProcessRanking r = new ProcessRanking();
        Map<Integer, ProcessRanking.Facts> m = new HashMap<>();
        m.put(100, facts(f -> {
            f.activities = ProcessRanking.TOP;
            f.window = true;
        }));
        m.put(101, facts(f -> f.foregroundService = true));
        same(r.update(m, 0), List.of(), "nothing is cached");
        same(r.next(), Long.MAX_VALUE, "no deadline");
        for (int i = 1; i <= 4; i++) {
            m.put(i, facts(f -> { }));
            same(r.update(m, i * MIN), List.of(), "cached " + i);
        }
        same(r.next(), 11 * MIN, "the first one's age");
        same(r.lru(4), 1, "used last");
        same(r.lru(1), 4, "used first");
        same(r.lru(100), 0, "not cached");
        // The first is used again, so the second is the oldest.
        m.get(1).working = true;
        same(r.update(m, 5 * MIN), List.of(), "in use");
        m.get(1).working = false;
        same(r.update(m, 6 * MIN), List.of(), "cached again");
        m.put(5, facts(f -> { }));
        same(r.update(m, 7 * MIN), List.of("2 TOO_MANY"), "the fifth ends the oldest");
        same(r.update(m, 7 * MIN), List.of(), "told once");
        m.remove(2);
        same(r.next(), 13 * MIN, "the third one's age");
        same(r.update(m, 13 * MIN), List.of("3 TOO_OLD"), "too old");
        m.remove(3);
        // Only those in use stay in the end.
        same(r.update(m, 60 * MIN), List.of("4 TOO_OLD", "1 TOO_OLD", "5 TOO_OLD"), "all old");
    }

    /** Several processes of one app: its own limit, and one on their memory. */
    private static void limitsOfAnApp() {
        ProcessRanking r = new ProcessRanking();
        Map<Integer, ProcessRanking.Facts> m = new HashMap<>();
        for (int i = 1; i <= 3; i++) {
            boolean main = i == 1;
            m.put(i, facts(f -> {
                f.app = 10;
                f.main = main;
            }));
            same(r.update(m, i), i < 3 ? List.of() : List.of("1 TOO_MANY"), "of one app: " + i);
        }
        m.remove(1);
        // Another app is not concerned.
        m.put(4, facts(f -> f.app = 11));
        same(r.update(m, 4), List.of(), "of two apps");

        r = new ProcessRanking();
        r.setLimits(new ProcessRanking.Limits(10, 5, 100));
        m.clear();
        m.put(1, facts(f -> f.app = 10));
        m.put(2, facts(f -> {
            f.app = 10;
            f.main = false;
        }));
        r.update(m, 1);
        r.setMemory(1, 1000);
        r.setMemory(2, 60);
        same(r.update(m, 2), List.of(), "a main process does not count");
        m.put(3, facts(f -> {
            f.app = 11;
            f.main = false;
        }));
        same(r.update(m, 3), List.of(), "its memory is not known yet");
        r.setMemory(3, 50);
        same(r.update(m, 4), List.of("2 TOO_LARGE"), "the older one of the two");
        r.setMemory(9, 50);
    }

    /** An app is idle when none of its processes is in use. */
    private static void idleByApp() {
        ProcessRanking r = new ProcessRanking();
        Map<Integer, ProcessRanking.Facts> m = new HashMap<>();
        m.put(1, facts(f -> {
            f.app = 10;
            f.activities = ProcessRanking.TOP;
        }));
        m.put(2, facts(f -> {
            f.app = 10;
            f.main = false;
            f.service = true;
        }));
        m.put(3, facts(f -> {
            f.app = 11;
            f.service = true;
        }));
        r.update(m, 0);
        same(r.idle(2), false, "the user uses its main process");
        same(r.idle(3), true, "another app");
        same(ProcessRanking.appState(m, 2), ProcessRanking.TOP, "the app's state");
        same(ProcessRanking.appState(m, 3), ProcessRanking.SERVICE, "another app's state");
        same(ProcessRanking.appState(m, 9), ProcessRanking.CACHED_EMPTY, "does not run");
        m.remove(1);
        r.update(m, 1000);
        same(r.idle(2), false, "the main process just ended");
        r.update(m, 61_000);
        same(r.idle(2), true, "a minute later");
        // A process started now belongs to the idle app.
        m.put(4, facts(f -> {
            f.app = 10;
            f.main = false;
        }));
        r.update(m, 61_001);
        same(r.idle(4), true, "of an idle app");
    }

    private static void endsOnRequest() {
        same(ProcessRanking.endsOnRequest(ProcessRanking.TOP), false, "in use");
        same(ProcessRanking.endsOnRequest(ProcessRanking.FOREGROUND_SERVICE), false, "playing");
        same(ProcessRanking.endsOnRequest(ProcessRanking.TRANSIENT_BACKGROUND), false, "heard");
        same(ProcessRanking.endsOnRequest(ProcessRanking.RECEIVER), false, "receives");
        same(ProcessRanking.endsOnRequest(ProcessRanking.SERVICE), true, "a started service");
        same(ProcessRanking.endsOnRequest(ProcessRanking.CACHED_EMPTY), true, "cached");
    }

    private static void idle() {
        ProcessRanking r = new ProcessRanking();
        Map<Integer, ProcessRanking.Facts> m = new HashMap<>();
        m.put(1, facts(f -> {
            f.activities = ProcessRanking.TOP;
            f.window = true;
            f.service = true;
        }));
        m.put(2, facts(f -> f.working = true));
        r.update(m, 0);
        same(r.idle(1), false, "in use");
        same(r.idle(2), true, "started in the background");
        same(r.idle(3), true, "does not run");
        m.get(1).activities = ProcessRanking.CACHED_ACTIVITY;
        r.update(m, 1000);
        same(r.idle(1), false, "just minimized");
        same(r.next(), 61_000L, "when it is idle");
        r.update(m, 60_999);
        same(r.idle(1), false, "not yet");
        r.update(m, 61_000);
        same(r.idle(1), true, "a minute later");
        m.get(1).activities = ProcessRanking.TOP;
        r.update(m, 62_000);
        same(r.idle(1), false, "in use again");
        m.get(1).activities = -1;
        m.get(1).audible = true;
        r.update(m, 63_000);
        r.update(m, 200_000);
        same(r.idle(1), false, "the user hears it");
    }

    /**
     * The service of an app bound by another app in the foreground: when
     * the client leaves and lets go, the service's app is not idle for a
     * minute, and a start of another of its services is not refused then
     * (ServiceRules.backgroundStartRefused). After the minute it is, unless
     * the app is on the power-save allowlist or persistent.
     */
    private static void backgroundStarts() {
        ProcessRanking r = new ProcessRanking();
        Map<Integer, ProcessRanking.Facts> m = new HashMap<>();
        m.put(1, facts(f -> {
            f.activities = ProcessRanking.TOP;
            f.window = true;
        }));
        m.put(2, facts(f -> f.clients.add(new ProcessRanking.Client(1, false))));
        r.update(m, 0);
        same(r.state(2), ProcessRanking.BOUND_TOP, "bound by the top app");
        same(r.idle(2), false, "bound by the top app");
        // The client's window closes; it is cached and still bound.
        m.get(1).activities = -1;
        m.get(1).window = false;
        r.update(m, 1000);
        same(r.state(2), ProcessRanking.CACHED_EMPTY, "bound by a cached app");
        // It lets go a few seconds later.
        m.get(2).clients.clear();
        r.update(m, 4000);
        same(ServiceRules.backgroundStartRefused(36, r.idle(2), false, false), false,
                "a start within the minute");
        r.update(m, 60_999);
        same(ServiceRules.backgroundStartRefused(36, r.idle(2), false, false), false,
                "a start at the end of the minute");
        r.update(m, 61_000);
        same(ServiceRules.backgroundStartRefused(36, r.idle(2), false, false), true,
                "a start after the minute");
        same(ServiceRules.backgroundStartRefused(36, r.idle(2), false, true), false,
                "on the power-save allowlist");
        same(ServiceRules.backgroundStartRefused(36, r.idle(2), true, false), false,
                "persistent");
        same(ServiceRules.backgroundStartRefused(25, r.idle(2), false, false), false,
                "targets API 25");
        same(ServiceRules.backgroundStartRefused(26, r.idle(3), false, false), true,
                "an app that does not run");
    }

    private static void memory() {
        ProcessRanking r = new ProcessRanking();
        Map<Integer, ProcessRanking.Facts> m = new HashMap<>();
        m.put(1, facts(f -> f.activities = ProcessRanking.TOP));
        m.put(2, facts(f -> f.window = true));
        m.put(3, facts(f -> f.foregroundService = true));
        m.put(4, facts(f -> f.audible = true));
        m.put(5, facts(f -> f.service = true));
        m.put(6, facts(f -> { }));
        r.update(m, 0);
        m.put(7, facts(f -> { }));
        r.update(m, 1);
        same(r.trimLevel(1), 0, "enough memory");
        same(r.trimLevel(5), 0, "enough memory for a service");
        same(r.trimLevel(7), ProcessRanking.TRIM_BACKGROUND, "cached");
        r.setLowMemory(true, 1000);
        same(r.update(m, 1000), List.of(), "the apps hear of it first");
        same(r.trimLevel(1), 0, "the focused one");
        same(r.trimLevel(2), ProcessRanking.TRIM_BACKGROUND, "minimized");
        same(r.trimLevel(3), ProcessRanking.TRIM_RUNNING_LOW, "playing");
        same(r.trimLevel(6), ProcessRanking.TRIM_COMPLETE, "next to end");
        same(r.next(), 2000L, "a step later");
        same(r.update(m, 1500), List.of(), "not yet");
        same(r.update(m, 2000), List.of("6 LOW_MEMORY"), "the oldest");
        m.remove(6);
        same(r.update(m, 2500), List.of(), "one a second");
        same(r.update(m, 3000), List.of("7 LOW_MEMORY"), "the next");
        m.remove(7);
        same(r.update(m, 4000), List.of("5 LOW_MEMORY"), "a background service last");
        m.remove(5);
        same(r.update(m, 60_000), List.of(), "nothing the user sees or hears");
        r.setLowMemory(false, 61_000);
        m.put(8, facts(f -> { }));
        same(r.update(m, 70_000), List.of(), "memory is back");
        same(r.lowMemory(), false, "memory is back");
    }

    /** An isolated process without its service ends at once, once. */
    private static void over() {
        ProcessRanking r = new ProcessRanking();
        Map<Integer, ProcessRanking.Facts> m = new HashMap<>();
        m.put(1, facts(f -> f.activities = ProcessRanking.TOP));
        m.put(2, facts(f -> {
            f.app = 1;
            f.main = false;
            f.clients.add(new ProcessRanking.Client(1, false));
        }));
        same(r.update(m, 0), List.of(), "bound");
        m.put(2, facts(f -> {
            f.app = 1;
            f.main = false;
            f.over = true;
        }));
        same(r.update(m, 1), List.of("2 OVER"), "over");
        same(r.update(m, 2), List.of(), "told once");
    }

    /** The processes of an app the user closed end once nobody needs them (ADR 0291). */
    private static void closed() {
        ProcessRanking r = new ProcessRanking();
        Map<Integer, ProcessRanking.Facts> m = new HashMap<>();
        same(r.update(m, 0), List.of(), "no process");
        // Its window still closes; 2 plays, 3 works, 4 is bound to by 2,
        // 5 is its app's cached one and 6 is another app's.
        m.put(1, facts(f -> {
            f.app = 1;
            f.closed = true;
            f.window = true;
            f.activities = ProcessRanking.LAST_ACTIVITY;
        }));
        m.put(2, facts(f -> {
            f.app = 2;
            f.closed = true;
            f.foregroundService = true;
        }));
        m.put(3, facts(f -> {
            f.app = 3;
            f.closed = true;
            f.working = true;
        }));
        m.put(4, facts(f -> {
            f.app = 2;
            f.main = false;
            f.closed = true;
            f.clients.add(new ProcessRanking.Client(2, false));
        }));
        m.put(5, facts(f -> {
            f.app = 1;
            f.main = false;
            f.closed = true;
        }));
        m.put(6, facts(f -> f.app = 6));
        same(r.update(m, 1), List.of("5 CLOSED"), "only the one nobody needs");
        m.remove(5);
        m.put(1, facts(f -> {
            f.app = 1;
            f.closed = true;
        }));
        same(r.update(m, 2), List.of("1 CLOSED"), "its activities are gone");
        same(r.update(m, 3), List.of(), "told once");
        m.remove(1);
        m.put(3, facts(f -> {
            f.app = 3;
            f.closed = true;
        }));
        same(r.update(m, 4), List.of("3 CLOSED"), "it did its work");
        // Opened again before it ended, and closed again.
        m.put(3, facts(f -> {
            f.app = 3;
            f.window = true;
            f.activities = ProcessRanking.TOP;
        }));
        same(r.update(m, 5), List.of(), "opened again");
        m.put(3, facts(f -> {
            f.app = 3;
            f.closed = true;
        }));
        same(r.update(m, 6), List.of("3 CLOSED"), "closed again");
        m.remove(3);
        m.put(2, facts(f -> {
            f.app = 2;
            f.closed = true;
        }));
        same(new java.util.TreeSet<>(r.update(m, 7).stream().map(String::valueOf).toList()),
                List.of("2 CLOSED", "4 CLOSED"), "the player stopped");
        m.remove(2);
        m.remove(4);
        same(r.update(m, 8), List.of(), "the other app is kept");
        same(r.update(m, 1 + ProcessRanking.MAX_CACHED_MS), List.of("6 TOO_OLD"), "as before");
    }

    public static void main(String[] args) {
        closed();
        over();
        states();
        limits();
        limitsOfAnApp();
        idle();
        idleByApp();
        endsOnRequest();
        backgroundStarts();
        memory();
        System.out.println("ProcessRankingTest: ok");
    }
}
