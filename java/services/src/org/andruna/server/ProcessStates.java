package org.andruna.server;

import android.os.SystemClock;
import android.util.Slog;

import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Keeps the state of every app process up to date ({@link ProcessRanking})
 * and does what follows from it: the app and sysd hear of it, an app that
 * is not used any more trims its memory, its services stop once it is
 * idle, and processes nobody needs end.
 *
 * <p>Whoever changes what a process shows or runs calls {@link #changed};
 * the work is done on a thread of its own, so the caller may hold locks.
 */
final class ProcessStates {
    private static final String TAG = "AndrunaProcessStates";

    /** The activity manager's side. */
    interface Host {
        /** What every attached process shows and runs now, by pid. */
        Map<Integer, ProcessRanking.Facts> facts();

        /** {@code pid} is in {@code state} (PROCESS_STATE_*) from now on. */
        void state(int pid, int state);

        /** {@code pid} may use {@code uses} ({@link WhileInUse}) from now on. */
        void uses(int pid, int uses);

        /** {@code onTrimMemory(level)} in {@code pid}. */
        void trim(int pid, int level);

        /** The app of {@code pid} is idle: its started services stop. */
        void idle(int pid);

        void end(int pid, ProcessRanking.End.Why why);
    }

    /** What was told about a process. */
    private static final class Told {
        int state = -1;
        int uses = -1;
        int trim;
        boolean idle;
        /** It showed something since it was told TRIM_MEMORY_UI_HIDDEN. */
        boolean shown;
    }

    private final Host mHost;
    private final ProcessRanking mRanking = new ProcessRanking();
    private final WhileInUse mUses = new WhileInUse();
    /** Used on {@link #mThread} only. */
    private final Map<Integer, Told> mTold = new HashMap<>();
    private final Map<Integer, Integer> mTrimLevels = new java.util.concurrent.ConcurrentHashMap<>();
    private final AtomicBoolean mDue = new AtomicBoolean();
    private ScheduledFuture<?> mTimer;
    private final ScheduledExecutorService mThread = Executors.newSingleThreadScheduledExecutor(
            r -> {
                Thread t = new Thread(r, "process-states");
                t.setDaemon(true);
                return t;
            });

    ProcessStates(Host host) {
        mHost = host;
    }

    /** Something a process shows or runs changed. */
    void changed() {
        if (mDue.compareAndSet(false, true)) {
            mThread.execute(this::update);
        }
    }

    /** sysd's {@code memory low} and {@code memory normal}. */
    void lowMemory(boolean low) {
        Slog.i(TAG, low ? "Windows is short of memory" : "Windows has enough memory");
        mRanking.setLowMemory(low, SystemClock.elapsedRealtime());
        changed();
    }

    boolean lowMemory() {
        return mRanking.lowMemory();
    }

    /** sysd's {@code process-limits}. */
    void setLimits(ProcessRanking.Limits limits) {
        mRanking.setLimits(limits);
        changed();
    }

    ProcessRanking.Limits limits() {
        return mRanking.limits();
    }

    /** sysd's {@code process-memory}. */
    void setMemory(int pid, long bytes) {
        mRanking.setMemory(pid, bytes);
        changed();
    }

    /** The state of {@code pid} as things are now, not as they were last looked at. */
    int state(int pid) {
        return ProcessRanking.states(mHost.facts())
                .getOrDefault(pid, ProcessRanking.CACHED_EMPTY);
    }

    /**
     * Whether {@code pid} may use what {@code uses} says now: also what it
     * just gained and was not told yet.
     */
    boolean mayUse(int pid, int uses) {
        return (mUses.of(pid) & uses) == uses
                || (WhileInUse.due(mHost.facts()).getOrDefault(pid, 0) & uses) == uses;
    }

    /** Whether an activity of {@code pid} is in sight now. */
    boolean visible(int pid) {
        ProcessRanking.Facts f = mHost.facts().get(pid);
        return f != null && WhileInUse.visible(f.activities);
    }

    int lru(int pid) {
        return mRanking.lru(pid);
    }

    /** The last {@code onTrimMemory} level of {@code pid} that still holds, or 0. */
    int trimLevel(int pid) {
        return mTrimLevels.getOrDefault(pid, 0);
    }

    /** Whether the app of {@code pid} may start no background service. */
    boolean idle(int pid) {
        return mRanking.idle(pid) && ProcessRanking.appState(mHost.facts(), pid)
                > ProcessRanking.TRANSIENT_BACKGROUND;
    }

    private void update() {
        mDue.set(false);
        try {
            Map<Integer, ProcessRanking.Facts> facts = mHost.facts();
            long now = SystemClock.elapsedRealtime();
            List<ProcessRanking.End> ends = mRanking.update(facts, now);
            mUses.update(WhileInUse.due(facts), now);
            mTold.keySet().retainAll(facts.keySet());
            mTrimLevels.keySet().retainAll(facts.keySet());
            for (int pid : facts.keySet()) {
                tell(pid);
            }
            for (ProcessRanking.End e : ends) {
                // Not one that is needed since it was looked at.
                if (state(e.pid) >= mRanking.state(e.pid)) {
                    mHost.end(e.pid, e.why);
                } else {
                    changed();
                }
            }
        } catch (RuntimeException e) {
            Slog.e(TAG, "the process states were not updated", e);
        }
        if (mTimer != null) {
            mTimer.cancel(false);
            mTimer = null;
        }
        long next = Math.min(mRanking.next(), mUses.next());
        if (next != Long.MAX_VALUE) {
            mTimer = mThread.schedule(this::update,
                    Math.max(next - SystemClock.elapsedRealtime(), 1), TimeUnit.MILLISECONDS);
        }
    }

    private void tell(int pid) {
        Told told = mTold.computeIfAbsent(pid, p -> new Told());
        int state = mRanking.state(pid);
        if (state != told.state) {
            told.state = state;
            mHost.state(pid, state);
        }
        int uses = mUses.of(pid);
        if (uses != told.uses) {
            told.uses = uses;
            mHost.uses(pid, uses);
        }
        boolean shows = state <= ProcessRanking.IMPORTANT_FOREGROUND
                && state != ProcessRanking.FOREGROUND_SERVICE
                && state != ProcessRanking.BOUND_FOREGROUND_SERVICE;
        int level = mRanking.trimLevel(pid);
        // Told once, and no level that holds: RUNNING_LOW is a lower number
        // and is news after it.
        if (told.shown && !shows && level < ProcessRanking.TRIM_UI_HIDDEN) {
            mHost.trim(pid, ProcessRanking.TRIM_UI_HIDDEN);
        }
        told.shown = shows;
        if (level > told.trim) {
            mHost.trim(pid, level);
        }
        told.trim = level;
        mTrimLevels.put(pid, told.trim);
        boolean idle = mRanking.idle(pid);
        if (idle && !told.idle) {
            mHost.idle(pid);
        }
        told.idle = idle;
    }
}
