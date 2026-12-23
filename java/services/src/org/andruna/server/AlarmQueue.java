package org.andruna.server;

import java.util.ArrayList;
import java.util.Iterator;
import java.util.List;
import java.util.function.Predicate;

/**
 * The alarm service's schedule (ADR 0105), without Android types so the
 * host tests run it: alarms by key (a pending intent's or a listener's
 * Binder), the next time one is due, and the due ones with repeating
 * alarms moved on.
 *
 * <p>Times follow AlarmManager: {@code RTC} types in wall-clock
 * milliseconds, {@code ELAPSED_REALTIME} types in milliseconds since boot.
 * An alarm is due at the start of its window: Android may deliver an
 * inexact alarm anywhere in its window, and the start is the earliest
 * time it allows. As AlarmManagerService does for apps, a trigger less
 * than {@link #MIN_FUTURITY_MS} ahead is moved to that and a repeat
 * interval below {@link #MIN_INTERVAL_MS} is raised to it.
 */
final class AlarmQueue<K> {
    /** AlarmManager's types. */
    static final int RTC_WAKEUP = 0;
    static final int RTC = 1;
    static final int ELAPSED_REALTIME_WAKEUP = 2;
    static final int ELAPSED_REALTIME = 3;

    /** AlarmManagerService's {@code MIN_FUTURITY} default for apps. */
    static final long MIN_FUTURITY_MS = 5_000;
    /** AlarmManagerService's {@code MIN_INTERVAL} default. */
    static final long MIN_INTERVAL_MS = 60_000;
    /** Differences of the wall clock that are no change of it. */
    static final long CLOCK_SLACK_MS = 1_000;
    /** An alarm further away does not start Andruna: "never", as apps say it. */
    static final long FAR_MS = 10L * 365 * 24 * 60 * 60 * 1000;

    /** Whether an alarm starts Andruna while it is stopped (ADR 0234). */
    enum Start {
        /** Not: it is delivered when Andruna runs again. */
        NO,
        /** At its time: exact, an alarm clock, or allowed while idle. */
        ON_TIME,
        /** Soon after it, together with others: an inexact wakeup alarm. */
        LATER
    }

    /** The two clocks, injected by the tests. */
    interface Clock {
        /** {@code SystemClock.elapsedRealtime()}. */
        long elapsed();

        /** {@code System.currentTimeMillis()}. */
        long wall();
    }

    /** One alarm. */
    static final class Alarm<K> {
        final K key;
        final String packageName;
        final int uid;
        final int type;
        /** When it is due, in its type's clock. */
        long when;
        final long interval;
        /** What delivery needs (a pending intent or a listener). */
        final Object payload;
        /** For setAlarmClock: what getNextAlarmClock reports. */
        final Object alarmClock;
        Start start = Start.NO;
        /** Deliveries this alarm stands for (a repeating alarm that missed some). */
        int count;

        Alarm(K key, String packageName, int uid, int type, long when, long interval,
                Object payload, Object alarmClock) {
            this.key = key;
            this.packageName = packageName;
            this.uid = uid;
            this.type = type;
            this.when = when;
            this.interval = interval;
            this.payload = payload;
            this.alarmClock = alarmClock;
        }

        boolean wakeup() {
            return type == RTC_WAKEUP || type == ELAPSED_REALTIME_WAKEUP;
        }

        boolean rtc() {
            return type == RTC_WAKEUP || type == RTC;
        }
    }

    private final Clock mClock;
    private final List<Alarm<K>> mAlarms = new ArrayList<>();
    /** The wall clock less the elapsed one, as of the last change of the wall clock. */
    private long mOffset;

    AlarmQueue(Clock clock) {
        mClock = clock;
        mOffset = clock.wall() - clock.elapsed();
    }

    /**
     * Whether the wall clock was changed since the last call: elapsed
     * alarms have another wall-clock time then. Small differences are the
     * two clocks being read one after the other.
     */
    synchronized boolean clockChanged() {
        long offset = mClock.wall() - mClock.elapsed();
        if (Math.abs(offset - mOffset) <= CLOCK_SLACK_MS) {
            return false;
        }
        mOffset = offset;
        return true;
    }

    /**
     * Schedules an alarm, replacing one with the same key (AlarmManager's
     * rule for the same PendingIntent or listener). {@code core} callers
     * (the system) get no minimum futurity.
     */
    synchronized Alarm<K> set(K key, String packageName, int uid, int type, long trigger,
            long interval, boolean core, Object payload, Object alarmClock) {
        if (type < RTC_WAKEUP || type > ELAPSED_REALTIME) {
            throw new IllegalArgumentException("Invalid alarm type " + type);
        }
        if (trigger < 0) {
            // AlarmManagerService: a negative trigger is "now".
            trigger = 0;
        }
        if (interval > 0 && interval < MIN_INTERVAL_MS && !core) {
            interval = MIN_INTERVAL_MS;
        }
        long now = now(type);
        long min = now + (core ? 0 : MIN_FUTURITY_MS);
        if (trigger < min) {
            trigger = min;
        }
        removeKey(key);
        Alarm<K> a = new Alarm<>(key, packageName, uid, type, trigger, Math.max(0, interval),
                payload, alarmClock);
        mAlarms.add(a);
        return a;
    }

    /**
     * Puts back an alarm that was kept while Andruna was stopped, due at
     * {@code wall} on the wall clock (at once when that has passed). One
     * set since then with the same key stays.
     */
    synchronized Alarm<K> restore(K key, String packageName, int uid, int type, long wall,
            long interval, Start start, Object payload, Object alarmClock) {
        if (type < RTC_WAKEUP || type > ELAPSED_REALTIME) {
            return null;
        }
        for (Alarm<K> a : mAlarms) {
            if (a.key.equals(key)) {
                return null;
            }
        }
        boolean rtc = type == RTC_WAKEUP || type == RTC;
        Alarm<K> a = new Alarm<>(key, packageName, uid, type,
                rtc ? wall : wall - mOffset, Math.max(0, interval),
                payload, alarmClock);
        a.start = start;
        mAlarms.add(a);
        return a;
    }

    /** The alarms now, in no order. */
    synchronized List<Alarm<K>> all() {
        return new ArrayList<>(mAlarms);
    }

    /** The wall-clock time of the first alarm with {@code start} that is not {@link #FAR_MS} away, or -1. */
    synchronized long firstWall(Start start) {
        long best = -1;
        long far = mClock.wall() + FAR_MS;
        for (Alarm<K> a : mAlarms) {
            if (a.start == start && wallTime(a) < far) {
                long w = Math.max(0, wallTime(a));
                best = best < 0 ? w : Math.min(best, w);
            }
        }
        return best;
    }

    /** Removes the alarm with {@code key}; true when there was one. */
    synchronized boolean remove(K key) {
        return removeKey(key);
    }

    /** Removes the alarms that match; their number. */
    synchronized int removeIf(Predicate<Alarm<K>> p) {
        int n = 0;
        for (Iterator<Alarm<K>> it = mAlarms.iterator(); it.hasNext(); ) {
            if (p.test(it.next())) {
                it.remove();
                n++;
            }
        }
        return n;
    }

    private boolean removeKey(K key) {
        return removeIf(a -> a.key.equals(key)) > 0;
    }

    synchronized int size() {
        return mAlarms.size();
    }

    /**
     * Milliseconds from now until the next alarm is due (0 when one is due
     * now), or -1 when there is none.
     */
    synchronized long delay() {
        long best = -1;
        for (Alarm<K> a : mAlarms) {
            long d = Math.max(0, a.when - now(a.type));
            if (best < 0 || d < best) {
                best = d;
            }
        }
        return best;
    }

    /**
     * The alarms due now, in the order they became due. A one-time alarm
     * leaves the queue; a repeating one moves to its next time after now,
     * with {@link Alarm#count} the deliveries it stands for (Android's
     * EXTRA_ALARM_COUNT).
     */
    synchronized List<Alarm<K>> takeDue() {
        List<Alarm<K>> due = new ArrayList<>();
        for (Iterator<Alarm<K>> it = mAlarms.iterator(); it.hasNext(); ) {
            Alarm<K> a = it.next();
            long now = now(a.type);
            if (a.when > now) {
                continue;
            }
            if (a.interval > 0) {
                long missed = (now - a.when) / a.interval;
                a.count = (int) Math.min(Integer.MAX_VALUE, missed + 1);
                Alarm<K> d = new Alarm<>(a.key, a.packageName, a.uid, a.type, a.when, a.interval,
                        a.payload, a.alarmClock);
                d.count = a.count;
                due.add(d);
                a.when += (missed + 1) * a.interval;
            } else {
                a.count = 1;
                due.add(a);
                it.remove();
            }
        }
        due.sort((x, y) -> Long.compare(x.when - now(x.type), y.when - now(y.type)));
        return due;
    }

    /**
     * The next alarm clock (setAlarmClock) to go off, as a wall-clock time
     * and its info, or null.
     */
    synchronized Alarm<K> nextAlarmClock() {
        Alarm<K> best = null;
        long bestWall = 0;
        for (Alarm<K> a : mAlarms) {
            if (a.alarmClock == null) {
                continue;
            }
            long wall = wallTime(a);
            if (best == null || wall < bestWall) {
                best = a;
                bestWall = wall;
            }
        }
        return best;
    }

    /** When the next wakeup alarm is due, in elapsed time, or Long.MAX_VALUE. */
    synchronized long nextWakeupElapsed() {
        long best = Long.MAX_VALUE;
        for (Alarm<K> a : mAlarms) {
            if (a.wakeup()) {
                best = Math.min(best, mClock.elapsed() + Math.max(0, a.when - now(a.type)));
            }
        }
        return best;
    }

    /** The wall-clock time the alarm is due at (the last there is for one near the end of time). */
    synchronized long wallTime(Alarm<K> a) {
        if (a.rtc()) {
            return a.when;
        }
        return mOffset > 0 && a.when > Long.MAX_VALUE - mOffset ? Long.MAX_VALUE
                : a.when + mOffset;
    }

    private long now(int type) {
        return type == RTC_WAKEUP || type == RTC ? mClock.wall() : mClock.elapsed();
    }
}
