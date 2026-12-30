package org.andruna.server;

import java.util.ArrayList;
import java.util.Collection;
import java.util.Comparator;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * How important each app process is, in Android's process states, and
 * which of those nobody needs are ended (ADR 0187, stage 8).
 *
 * <p>A process is ranked by what it shows and runs, then raised by the
 * processes bound to it. One that does nothing of that is cached: it stays
 * so that its app opens again at once, at most as many as {@link Limits}
 * says and for at most {@link #MAX_CACHED_MS}, the least recently used
 * ended first. An app whose manifest names several processes (ADR 0262) has
 * a limit of its own, and its processes beside the main ones share a limit
 * on their memory. Whether an app is idle is asked of all its processes
 * together, as Android asks by uid.
 * While Windows is short of memory, one cached process ends per
 * {@link #LOW_MEMORY_STEP_MS}, then those that only run a background
 * service. A process of an app whose last window the user closed is not kept
 * at all when the user chose so ({@link Facts#closed}, ADR 0291).
 * A process with a window, with a foreground service, or that the
 * user hears is never ended.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class ProcessRanking {
    // ActivityManager.PROCESS_STATE_*.
    static final int TOP = 2;
    static final int BOUND_TOP = 3;
    static final int FOREGROUND_SERVICE = 4;
    static final int BOUND_FOREGROUND_SERVICE = 5;
    static final int IMPORTANT_FOREGROUND = 6;
    static final int TRANSIENT_BACKGROUND = 8;
    static final int SERVICE = 10;
    static final int RECEIVER = 11;
    static final int LAST_ACTIVITY = 15;
    static final int CACHED_ACTIVITY = 16;
    static final int CACHED_EMPTY = 19;

    // ComponentCallbacks2.TRIM_MEMORY_*.
    static final int TRIM_RUNNING_LOW = 10;
    static final int TRIM_UI_HIDDEN = 20;
    static final int TRIM_BACKGROUND = 40;
    static final int TRIM_MODERATE = 60;
    static final int TRIM_COMPLETE = 80;

    /**
     * How many processes nobody needs are kept. sysd says it at the start
     * ({@code process-limits}, crates/andruna-sysd/src/process_limits.rs,
     * where the numbers are kept).
     */
    static final class Limits {
        static final Limits DEFAULT = new Limits(4, 2, 512L << 20);

        /** Of all apps. */
        final int cached;
        /** Of one app. */
        final int cachedPerApp;
        /** Bytes the cached processes that are not their app's main one may have together. */
        final long cachedMemory;

        Limits(int cached, int cachedPerApp, long cachedMemory) {
            this.cached = cached;
            this.cachedPerApp = cachedPerApp;
            this.cachedMemory = cachedMemory;
        }
    }

    /** How long one of them is kept. */
    static final long MAX_CACHED_MS = 10 * 60_000;
    /** Time between two ends while memory is low: Windows' signal follows late. */
    static final long LOW_MEMORY_STEP_MS = 1_000;

    /**
     * How long an app may go on as if it were in use after it went to the
     * background; then it is idle: its started services stop and it may
     * start none (ActivityManagerConstants.BACKGROUND_SETTLE_TIME).
     */
    static final long IDLE_MS = 60_000;

    /** A process bound to another one's service. */
    static final class Client {
        final int pid;
        /** BIND_WAIVE_PRIORITY: the binding does not raise the service's process. */
        final boolean waivesPriority;
        /** BIND_INCLUDE_CAPABILITIES: what the client may use, the service may ({@link WhileInUse}). */
        final boolean passesUses;

        Client(int pid, boolean waivesPriority) {
            this(pid, waivesPriority, false);
        }

        Client(int pid, boolean waivesPriority, boolean passesUses) {
            this.pid = pid;
            this.waivesPriority = waivesPriority;
            this.passesUses = passesUses;
        }
    }

    /** What a process shows and runs now. */
    static final class Facts {
        /** Its app, which may have other processes (the uid); -1: it has no other. */
        int app = -1;
        /** It is its package's main process. */
        boolean main = true;
        /** The state its activities give it, or -1 without any. */
        int activities = -1;
        /** It has a task window, if only a minimized one. */
        boolean window;
        boolean foregroundService;
        /** What its foreground services may use ({@link WhileInUse}). */
        int serviceUses;
        /** The user hears it. */
        boolean audible;
        /** A receiver or a job runs, or a start waits for it. */
        boolean working;
        /** A service of it is started. */
        boolean service;
        /** It ran an isolated service, which is gone: nothing can use it again. */
        boolean over;
        /** The user closed its app and does not want it kept (ADR 0291). */
        boolean closed;
        final List<Client> clients = new ArrayList<>();
    }

    /** One process to end and why. */
    static final class End {
        enum Why { TOO_MANY, TOO_LARGE, TOO_OLD, LOW_MEMORY, OVER, CLOSED }

        final int pid;
        final Why why;

        End(int pid, Why why) {
            this.pid = pid;
            this.why = why;
        }

        @Override
        public String toString() {
            return pid + " " + why;
        }
    }

    private static final class Entry {
        final int pid;
        int state = CACHED_EMPTY;
        /** It was ranked at least once. */
        boolean ranked;
        /** When it became cached. */
        long cachedAt;
        long order;
        /** It was told to end: not counted and not ended again. */
        boolean ending;
        /** {@link Facts#over}. */
        boolean over;
        /** {@link Facts#closed}. */
        boolean closed;
        /** Its app and whether it is the main process of it. */
        App app;
        boolean main;
        /** Its private memory when it became cached, once sysd said so. */
        long memory;

        Entry(int pid) {
            this.pid = pid;
        }
    }

    /**
     * Whether killBackgroundProcesses ends a process in {@code state}:
     * Android ends those from its service level on (SERVICE_ADJ), and a
     * process that runs a receiver is above it.
     */
    static boolean endsOnRequest(int state) {
        return state >= SERVICE && state != RECEIVER;
    }

    /** The processes of one app together. */
    private static final class App {
        /** When the last of them went to the background; NEVER while one is not there. */
        long backgroundAt = NEVER;
        boolean idle;
        /** It was ranked at least once. */
        boolean ranked;
        /** For {@link #update}: one of them is not in the background. */
        boolean foreground;
    }

    private final Map<Integer, Entry> mEntries = new HashMap<>();
    /** By {@link Facts#app}; those without one by {@code -1 - pid}. */
    private final Map<Integer, App> mApps = new HashMap<>();
    private Limits mLimits = Limits.DEFAULT;
    private long mOrder;
    private boolean mLow;
    private long mLowStep;
    private long mNext = Long.MAX_VALUE;

    private static final long NEVER = Long.MAX_VALUE;

    /** ActivityManager.isProcStateBackground, but not for one the user hears. */
    private static boolean background(int state) {
        return state > TRANSIENT_BACKGROUND;
    }

    static boolean cached(int state) {
        return state >= CACHED_ACTIVITY;
    }

    /** The states of {@code processes}, by pid. */
    static Map<Integer, Integer> states(Map<Integer, Facts> processes) {
        Map<Integer, Integer> states = new HashMap<>();
        for (Map.Entry<Integer, Facts> e : processes.entrySet()) {
            states.put(e.getKey(), own(e.getValue()));
        }
        // A binding only ever raises a process, to a state of a finite
        // list, so this ends, also when two processes are bound to each
        // other.
        boolean changed = true;
        while (changed) {
            changed = false;
            for (Map.Entry<Integer, Facts> e : processes.entrySet()) {
                int state = states.get(e.getKey());
                int best = state;
                for (Client c : e.getValue().clients) {
                    Integer client = states.get(c.pid);
                    if (client != null && !c.waivesPriority && c.pid != e.getKey()) {
                        best = Math.min(best, bound(client));
                    }
                }
                if (best < state) {
                    states.put(e.getKey(), best);
                    changed = true;
                }
            }
        }
        return states;
    }

    private static int appOf(int pid, Facts f) {
        return f.app >= 0 ? f.app : -1 - pid;
    }

    /** The most important state of the app of {@code pid} among {@code processes}. */
    static int appState(Map<Integer, Facts> processes, int pid) {
        Facts own = processes.get(pid);
        if (own == null) {
            return CACHED_EMPTY;
        }
        int best = CACHED_EMPTY;
        for (Map.Entry<Integer, Integer> e : states(processes).entrySet()) {
            if (appOf(e.getKey(), processes.get(e.getKey())) == appOf(pid, own)) {
                best = Math.min(best, e.getValue());
            }
        }
        return best;
    }

    private static int own(Facts f) {
        int state = CACHED_EMPTY;
        if (f.activities >= 0) {
            state = f.activities;
        }
        if (f.window) {
            state = Math.min(state, LAST_ACTIVITY);
        }
        if (f.service) {
            state = Math.min(state, SERVICE);
        }
        if (f.working) {
            state = Math.min(state, RECEIVER);
        }
        if (f.audible) {
            state = Math.min(state, TRANSIENT_BACKGROUND);
        }
        if (f.foregroundService) {
            state = Math.min(state, FOREGROUND_SERVICE);
        }
        return state;
    }

    /** The state a process gets from a client in {@code client}. */
    private static int bound(int client) {
        if (client <= BOUND_TOP) {
            return BOUND_TOP;
        }
        if (client <= BOUND_FOREGROUND_SERVICE) {
            return BOUND_FOREGROUND_SERVICE;
        }
        if (client <= TRANSIENT_BACKGROUND) {
            return client;
        }
        if (client < LAST_ACTIVITY) {
            return SERVICE;
        }
        // A minimized window keeps its own process; what that one is bound
        // to is needed when it comes back, and may be ended for memory.
        return client == LAST_ACTIVITY ? SERVICE : client;
    }

    /**
     * Takes the processes as they are at {@code now} and answers which to
     * end. Call again after each change and at {@link #next}.
     */
    synchronized List<End> update(Map<Integer, Facts> processes, long now) {
        mEntries.keySet().retainAll(processes.keySet());
        Map<Integer, Integer> states = states(processes);
        List<Integer> pids = new ArrayList<>(states.keySet());
        pids.sort(null);
        java.util.Set<Integer> apps = new java.util.HashSet<>();
        for (App a : mApps.values()) {
            a.foreground = false;
        }
        for (int pid : pids) {
            Facts f = processes.get(pid);
            Entry e = mEntries.computeIfAbsent(pid, Entry::new);
            int state = states.get(pid);
            if (cached(state) && (!e.ranked || !cached(e.state))) {
                e.cachedAt = now;
                e.order = ++mOrder;
            }
            apps.add(appOf(pid, f));
            e.app = mApps.computeIfAbsent(appOf(pid, f), a -> new App());
            e.app.foreground |= !background(state);
            e.main = f.main;
            e.over = f.over;
            e.closed = f.closed;
            e.ranked = true;
            // Needed again before it ended: whoever ends it looks again.
            e.ending &= state >= e.state;
            e.state = state;
        }
        mApps.keySet().retainAll(apps);
        for (App a : mApps.values()) {
            if (a.foreground) {
                a.backgroundAt = NEVER;
                a.idle = false;
            } else if (!a.ranked) {
                // It never was in the foreground.
                a.backgroundAt = now;
                a.idle = true;
            } else if (a.backgroundAt == NEVER) {
                a.backgroundAt = now;
            }
            a.ranked = true;
        }
        List<End> ends = new ArrayList<>();
        List<Entry> cached = new ArrayList<>();
        for (Entry e : mEntries.values()) {
            if (e.over && !e.ending) {
                end(e, End.Why.OVER, ends);
            } else if (e.closed && cached(e.state) && !e.ending) {
                end(e, End.Why.CLOSED, ends);
            } else if (cached(e.state) && !e.ending) {
                cached.add(e);
            }
        }
        cached.sort(Comparator.comparingLong(e -> e.order));
        mNext = Long.MAX_VALUE;
        for (App a : mApps.values()) {
            if (a.backgroundAt == NEVER || a.idle) {
                continue;
            }
            if (now - a.backgroundAt >= IDLE_MS) {
                a.idle = true;
            } else {
                mNext = Math.min(mNext, a.backgroundAt + IDLE_MS);
            }
        }
        // From the newest on: those beyond a limit are the oldest.
        Map<App, Integer> kept = new HashMap<>();
        long memory = 0;
        for (int i = cached.size() - 1; i >= 0; i--) {
            Entry e = cached.get(i);
            if (kept.getOrDefault(e.app, 0) >= mLimits.cachedPerApp) {
                end(cached.remove(i), End.Why.TOO_MANY, ends);
                continue;
            }
            if (!e.main && memory + e.memory > mLimits.cachedMemory) {
                end(cached.remove(i), End.Why.TOO_LARGE, ends);
                continue;
            }
            kept.merge(e.app, 1, Integer::sum);
            memory += e.main ? 0 : e.memory;
        }
        while (cached.size() > mLimits.cached) {
            end(cached.remove(0), End.Why.TOO_MANY, ends);
        }
        while (!cached.isEmpty() && now - cached.get(0).cachedAt >= MAX_CACHED_MS) {
            end(cached.remove(0), End.Why.TOO_OLD, ends);
        }
        if (!cached.isEmpty()) {
            mNext = Math.min(mNext, cached.get(0).cachedAt + MAX_CACHED_MS);
        }
        if (mLow) {
            if (now >= mLowStep) {
                Entry e = cached.isEmpty() ? leastOfServices() : cached.remove(0);
                if (e != null) {
                    end(e, End.Why.LOW_MEMORY, ends);
                }
                mLowStep = now + LOW_MEMORY_STEP_MS;
            }
            mNext = Math.min(mNext, mLowStep);
        }
        return ends;
    }

    /** A process that only runs a background service, or null. */
    private Entry leastOfServices() {
        Entry best = null;
        for (Entry e : mEntries.values()) {
            if (e.state == SERVICE && !e.ending && (best == null || e.pid < best.pid)) {
                best = e;
            }
        }
        return best;
    }

    private static void end(Entry e, End.Why why, List<End> ends) {
        e.ending = true;
        ends.add(new End(e.pid, why));
    }

    /** When {@link #update} has something to do without a change; Long.MAX_VALUE for never. */
    synchronized long next() {
        return mNext;
    }

    /**
     * Windows is short of memory, or not any more. The apps hear of it
     * first ({@link #trimLevel}): the first end comes a step later.
     */
    synchronized void setLowMemory(boolean low, long now) {
        if (low && !mLow) {
            mLowStep = now + LOW_MEMORY_STEP_MS;
        }
        mLow = low;
    }

    synchronized void setLimits(Limits limits) {
        mLimits = limits;
    }

    synchronized Limits limits() {
        return mLimits;
    }

    /** {@code pid}, which became cached, has {@code bytes} of private memory. */
    synchronized void setMemory(int pid, long bytes) {
        Entry e = mEntries.get(pid);
        if (e != null) {
            e.memory = bytes;
        }
    }

    /** Whether the app of {@code pid} is idle ({@link #IDLE_MS}), or does not run. */
    synchronized boolean idle(int pid) {
        Entry e = mEntries.get(pid);
        return e == null || e.app.idle;
    }

    synchronized boolean lowMemory() {
        return mLow;
    }

    /** The state of {@code pid} at the last {@link #update}; CACHED_EMPTY when it is unknown. */
    synchronized int state(int pid) {
        Entry e = mEntries.get(pid);
        return e != null ? e.state : CACHED_EMPTY;
    }

    /**
     * The place of a cached process from the one ended last (1) on, as
     * RunningAppProcessInfo.lru; 0 for one that is not cached.
     */
    synchronized int lru(int pid) {
        Entry me = mEntries.get(pid);
        if (me == null || !cached(me.state)) {
            return 0;
        }
        int place = 1;
        for (Entry e : mEntries.values()) {
            if (cached(e.state) && e.order > me.order) {
                place++;
            }
        }
        return place;
    }

    /**
     * What {@code onTrimMemory} gets in {@code pid} now, 0 for nothing. A
     * process nobody needs hears how near its end is; the others hear only
     * of low memory.
     */
    synchronized int trimLevel(int pid) {
        Entry e = mEntries.get(pid);
        if (e == null || e.ending) {
            return 0;
        }
        if (cached(e.state)) {
            int after = lru(pid) - 1;
            Collection<Entry> all = mEntries.values();
            int count = (int) all.stream().filter(x -> cached(x.state) && !x.ending).count();
            if (mLow && after == count - 1) {
                return TRIM_COMPLETE;
            }
            return after * 2 >= Math.max(count, mLimits.cached) ? TRIM_MODERATE : TRIM_BACKGROUND;
        }
        if (!mLow || e.state == TOP) {
            return 0;
        }
        return e.state >= SERVICE ? TRIM_BACKGROUND : TRIM_RUNNING_LOW;
    }
}
