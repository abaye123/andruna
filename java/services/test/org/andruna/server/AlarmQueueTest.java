package org.andruna.server;

import java.util.List;

/**
 * Host test of {@link AlarmQueue} and {@link ExactAlarms} (ADR 0105): the
 * schedule with a fake clock (minimum futurity and interval, replacement
 * by key, RTC and elapsed types, repeating alarms that missed deliveries,
 * removal, the next alarm clock) and the exact alarm permission rules.
 * Run by {@code python java/services/build.py --test}; exits 1 on a
 * failure.
 */
public final class AlarmQueueTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    static final class FakeClock implements AlarmQueue.Clock {
        long elapsed = 1_000_000;
        long wall = 1_700_000_000_000L;

        @Override
        public long elapsed() {
            return elapsed;
        }

        @Override
        public long wall() {
            return wall;
        }

        void advance(long ms) {
            elapsed += ms;
            wall += ms;
        }
    }

    static void schedule() {
        FakeClock c = new FakeClock();
        AlarmQueue<String> q = new AlarmQueue<>(c);
        check(q.delay() == -1, "empty queue has no delay");
        // 2 s ahead from an app: moved to the minimum futurity (5 s).
        q.set("a", "p", 10_000, AlarmQueue.ELAPSED_REALTIME, c.elapsed + 2_000, 0, false, "A",
                null);
        check(q.delay() == 5_000, "minimum futurity, got " + q.delay());
        // The system has none.
        q.set("s", "android", 1000, AlarmQueue.ELAPSED_REALTIME, c.elapsed + 2_000, 0, true, "S",
                null);
        check(q.delay() == 2_000, "system alarm 2 s, got " + q.delay());
        check(q.takeDue().isEmpty(), "nothing due yet");
        c.advance(2_000);
        List<AlarmQueue.Alarm<String>> due = q.takeDue();
        check(due.size() == 1 && due.get(0).key.equals("s") && due.get(0).count == 1,
                "the system alarm is due");
        check(q.size() == 1, "a one-time alarm leaves the queue");
        // Same key replaces.
        q.set("a", "p", 10_000, AlarmQueue.ELAPSED_REALTIME, c.elapsed + 60_000, 0, false, "A2",
                null);
        check(q.size() == 1 && q.delay() == 60_000, "same key replaces, got " + q.delay());
        // RTC: in wall-clock time; a wall-clock jump moves it.
        q.set("r", "p", 10_000, AlarmQueue.RTC, c.wall + 30_000, 0, false, "R", null);
        check(q.delay() == 30_000, "rtc 30 s, got " + q.delay());
        c.wall += 30_000;
        due = q.takeDue();
        check(due.size() == 1 && due.get(0).key.equals("r"), "rtc due after the clock moved");
        check(q.remove("a") && !q.remove("a") && q.size() == 0, "remove");
        boolean threw = false;
        try {
            q.set("t", "p", 1, 9, 0, 0, false, null, null);
        } catch (IllegalArgumentException e) {
            threw = true;
        }
        check(threw, "invalid type");
    }

    static void repeating() {
        FakeClock c = new FakeClock();
        AlarmQueue<String> q = new AlarmQueue<>(c);
        // An interval below a minute is raised to a minute.
        q.set("rep", "p", 10_000, AlarmQueue.ELAPSED_REALTIME_WAKEUP, c.elapsed + 10_000, 1_000,
                false, "X", null);
        c.advance(10_000);
        List<AlarmQueue.Alarm<String>> due = q.takeDue();
        check(due.size() == 1 && due.get(0).count == 1, "first repeat");
        check(q.size() == 1 && q.delay() == 60_000, "next in a minute, got " + q.delay());
        // 3.5 intervals later (due at +1, +2 and +3 minutes): one delivery
        // standing for 3, the next
        // after now.
        c.advance(60_000 * 3 + 30_000);
        due = q.takeDue();
        check(due.size() == 1 && due.get(0).count == 3, "missed count, got "
                + (due.isEmpty() ? -1 : due.get(0).count));
        check(q.delay() == 30_000, "next after now, got " + q.delay());
        check(q.nextWakeupElapsed() == c.elapsed + 30_000, "next wakeup");
        check(q.removeIf(a -> a.packageName.equals("p")) == 1 && q.size() == 0, "removeIf");
    }

    static void alarmClock() {
        FakeClock c = new FakeClock();
        AlarmQueue<String> q = new AlarmQueue<>(c);
        check(q.nextAlarmClock() == null, "no alarm clock");
        q.set("x", "p", 10_000, AlarmQueue.RTC_WAKEUP, c.wall + 120_000, 0, false, "X", "late");
        q.set("y", "p", 10_000, AlarmQueue.RTC_WAKEUP, c.wall + 60_000, 0, false, "Y", "early");
        q.set("z", "p", 10_000, AlarmQueue.ELAPSED_REALTIME, c.elapsed + 10_000, 0, false, "Z",
                null);
        AlarmQueue.Alarm<String> n = q.nextAlarmClock();
        check(n != null && "early".equals(n.alarmClock), "earliest alarm clock");
        check(n != null && q.wallTime(n) == c.wall + 60_000, "its wall time");
    }

    /** Kept alarms come back in their own clock, and say when Andruna starts (ADR 0234). */
    static void restored() {
        FakeClock c = new FakeClock();
        AlarmQueue<String> q = new AlarmQueue<>(c);
        check(q.firstWall(AlarmQueue.Start.ON_TIME) == -1, "nothing starts Andruna");
        q.restore("rtc", "p", 10_000, AlarmQueue.RTC_WAKEUP, c.wall + 50_000, 0,
                AlarmQueue.Start.ON_TIME, "R", null);
        // Due while Andruna was stopped: no minimum futurity, delivered now.
        q.restore("elapsed", "p", 10_000, AlarmQueue.ELAPSED_REALTIME_WAKEUP, c.wall - 90_000,
                60_000, AlarmQueue.Start.LATER, "E", null);
        q.restore("quiet", "p", 10_000, AlarmQueue.RTC, c.wall + 1_000, 0, AlarmQueue.Start.NO,
                "Q", null);
        check(q.restore("bad", "p", 10_000, 9, c.wall, 0, AlarmQueue.Start.NO, "B", null) == null,
                "an unknown type");
        check(q.all().size() == 3, "three alarms");
        check(q.firstWall(AlarmQueue.Start.ON_TIME) == c.wall + 50_000, "the exact one");
        check(q.firstWall(AlarmQueue.Start.LATER) == c.wall - 90_000, "the late one");
        List<AlarmQueue.Alarm<String>> due = q.takeDue();
        check(due.size() == 1 && due.get(0).key.equals("elapsed") && due.get(0).count == 2,
                "a repeating alarm once, with the missed count");
        check(q.firstWall(AlarmQueue.Start.LATER) == c.wall + 30_000,
                "it keeps its period and that it starts Andruna");
        // An alarm set since then stays.
        q.set("new", "p", 10_000, AlarmQueue.RTC, c.wall + 10_000, 0, false, "N", null);
        check(q.restore("new", "p", 10_000, AlarmQueue.RTC, c.wall + 99_000, 0,
                AlarmQueue.Start.NO, "O", null) == null, "the newer alarm stays");
    }

    /** An alarm at the end of time hides no other; a changed wall clock moves elapsed ones. */
    static void farAndClockChanges() {
        FakeClock c = new FakeClock();
        AlarmQueue<String> q = new AlarmQueue<>(c);
        for (int type : new int[] {AlarmQueue.ELAPSED_REALTIME_WAKEUP, AlarmQueue.RTC_WAKEUP}) {
            AlarmQueue.Alarm<String> never = q.set("never" + type, "p", 10_000, type,
                    Long.MAX_VALUE, 0, false, "N", null);
            never.start = AlarmQueue.Start.ON_TIME;
            check(q.wallTime(never) == Long.MAX_VALUE, "no overflow, type " + type);
        }
        check(q.firstWall(AlarmQueue.Start.ON_TIME) == -1, "never does not start Andruna");
        AlarmQueue.Alarm<String> a = q.set("soon", "q", 10_001,
                AlarmQueue.ELAPSED_REALTIME_WAKEUP, c.elapsed + 60_000, 0, false, "S", null);
        a.start = AlarmQueue.Start.ON_TIME;
        long due = c.wall + 60_000;
        check(q.firstWall(AlarmQueue.Start.ON_TIME) == due, "the other app's alarm");
        c.wall += 3;
        check(!q.clockChanged() && q.wallTime(a) == due, "a little apart is no change");
        c.wall -= 3_600_000;
        check(q.clockChanged() && !q.clockChanged(), "a change, once");
        check(q.wallTime(a) == due + 3 - 3_600_000, "due at the same moment");
        check(q.delay() == 60_000, "in a minute");
    }

    static void exactRules() {
        // Old apps and the system.
        check(ExactAlarms.allowed(false, 30, false, false, false), "target 30");
        check(ExactAlarms.allowed(true, 35, false, false, false), "system");
        // Not requested: no.
        check(!ExactAlarms.allowed(false, 31, false, false, false), "31 without the permission");
        // SCHEDULE_EXACT_ALARM: allowed by default up to 33, granted only from 34.
        check(ExactAlarms.allowed(false, 33, true, false, false), "33 requested");
        check(!ExactAlarms.allowed(false, 34, true, false, false), "34 requested, not granted");
        check(ExactAlarms.allowed(false, 34, true, true, false), "34 granted");
        // USE_EXACT_ALARM from 33.
        check(!ExactAlarms.allowed(false, 32, false, false, true), "USE_EXACT_ALARM at 32");
        check(ExactAlarms.allowed(false, 33, false, false, true), "USE_EXACT_ALARM at 33");
        check(ExactAlarms.needsPermission(31, true, false), "exact pending intent at 31");
        check(!ExactAlarms.needsPermission(30, true, false), "exact pending intent at 30");
        check(!ExactAlarms.needsPermission(34, true, true), "exact listener");
        check(!ExactAlarms.needsPermission(34, false, false), "inexact");
    }

    public static void main(String[] args) {
        schedule();
        repeating();
        alarmClock();
        restored();
        farAndClockChanges();
        exactRules();
        if (sFailures > 0) {
            System.out.println(sFailures + " failure(s)");
            System.exit(1);
        }
        System.out.println("AlarmQueueTest: ok");
    }
}
