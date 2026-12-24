package org.andruna.server;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * The starts of one service and whether it comes back after its process
 * ended, as Android's ServiceRecord and ActiveServices decide it
 * (ADR 0187, stage 7): what {@code onStartCommand} returned says which
 * starts are delivered again and whether the service is started without
 * one; clients bound with {@code BIND_AUTO_CREATE} bring it back in any
 * case. The first restart comes {@link #FIRST_DELAY_MS} after the end, each
 * further one after twice the time, until the service ran for
 * {@link #RESET_MS}. Not thread safe. Plain Java, so the host tests run it.
 *
 * @param <I> a start's intent
 */
final class ServiceRestart<I> {
    /** ActivityManagerConstants.DEFAULT_SERVICE_RESTART_DURATION. */
    static final long FIRST_DELAY_MS = 1_000;
    /** ActivityManagerConstants.DEFAULT_SERVICE_RESET_RUN_DURATION. */
    static final long RESET_MS = 60_000;
    /** A package whose processes crash twice in this time gets no restart. */
    static final long CRASH_WINDOW_MS = 60_000;
    /** {@link #died}: the service does not come back. */
    static final long NEVER = -1;

    // Service.START_* and START_FLAG_*.
    static final int START_STICKY_COMPATIBILITY = 0;
    static final int START_STICKY = 1;
    static final int START_NOT_STICKY = 2;
    static final int START_REDELIVER_INTENT = 3;
    static final int FLAG_REDELIVERY = 1;
    static final int FLAG_RETRY = 2;

    /** ServiceRecord.MAX_DELIVERY_COUNT and MAX_DONE_EXECUTING_COUNT. */
    private static final int MAX_DELIVERIES = 3;
    private static final int MAX_DONE = 6;

    /** What the end of a process means for its services. */
    enum Cause {
        /** A crash, the app's own exit, an end from outside: as Android after such an end. */
        ENDED,
        /** {@link #ENDED}, and it counts towards {@link #CRASH_WINDOW_MS}. */
        CRASHED,
        /**
         * The user closed the app's window: its started services end with
         * it; another app's connections bring one back.
         */
        CLOSED,
        /** Someone stopped the app, or the package changed: nothing comes back. */
        STOPPED;

        /** Of sysd's word in {@code process-exit} (crates/andruna-sysd/src/exits.rs). */
        static Cause of(String word) {
            switch (word) {
                case "crash":
                case "crash-native":
                    return CRASHED;
                case "exit":
                case "signal":
                case "killed":
                case "replaced":
                    return ENDED;
                case "window-closed":
                    return CLOSED;
                default:
                    return STOPPED;
            }
        }
    }

    /**
     * Whether a job runs again whose process ended for sysd's {@code word}:
     * not when the user stopped the app or cleared its data, which cancel
     * jobs on Android too. A process that ends for a permission or for a
     * component of it takes no job with it.
     */
    static boolean jobsGoOn(String word) {
        return !word.equals("stopped") && !word.equals("data-cleared");
    }

    /** One start (ServiceRecord.StartItem). */
    static final class Start<I> {
        /** Null for a sticky service that comes back without a start. */
        final I intent;
        final int id;
        int deliveries;
        int done;

        Start(I intent, int id) {
            this.intent = intent;
            this.id = id;
        }

        /** The flags its {@code onStartCommand} gets. */
        int flags() {
            return (deliveries > 1 ? FLAG_RETRY : 0) | (done > 0 ? FLAG_REDELIVERY : 0);
        }
    }

    private boolean mStarted;
    private final List<Start<I>> mPending = new ArrayList<>();
    /** Delivered, and not yet done with. */
    private final List<Start<I>> mDelivered = new ArrayList<>();
    private int mLastId;
    private boolean mStopIfKilled;
    /**
     * A restart with nothing to deliver still calls onStartCommand: the
     * last one returned anything but START_STICKY_COMPATIBILITY (Android's
     * callStart).
     */
    private boolean mCallsStart;
    /** The process ended since the last delivery, and that holds now. */
    private boolean mCallStart;
    private long mDelay;
    private long mRestartedAt;

    /** Whether the service is started (and not stopped since). */
    boolean started() {
        return mStarted;
    }

    int lastId() {
        return mLastId;
    }

    /** A start; {@link #deliver} gives it out. */
    void start(I intent) {
        mStarted = true;
        mPending.add(new Start<>(intent, nextId()));
    }

    private int nextId() {
        return ++mLastId;
    }

    /** The starts to send to the service, which runs: from now on they are delivered. */
    List<Start<I>> deliver() {
        if (mStarted && mCallStart && mPending.isEmpty()) {
            // Back after its process ended, with nothing to deliver: a
            // sticky service learns of it from a start without an intent.
            mPending.add(new Start<>(null, nextId()));
        }
        mCallStart = false;
        List<Start<I>> out = new ArrayList<>(mPending);
        if (out.size() > 1) {
            out.removeIf(s -> s.intent == null);
        }
        mPending.clear();
        for (Start<I> s : out) {
            s.deliveries++;
            mDelivered.add(s);
        }
        return out;
    }

    /** {@code onStartCommand} of the start {@code id} returned {@code result}. */
    void done(int id, int result) {
        switch (result) {
            case START_STICKY_COMPATIBILITY:
            case START_STICKY:
                mDelivered.removeIf(s -> s.id == id);
                mStopIfKilled = false;
                mCallsStart = result == START_STICKY;
                break;
            case START_NOT_STICKY:
                mDelivered.removeIf(s -> s.id == id);
                if (mLastId == id) {
                    mStopIfKilled = true;
                }
                mCallsStart = true;
                break;
            case START_REDELIVER_INTENT:
                for (Start<I> s : mDelivered) {
                    if (s.id == id) {
                        s.deliveries = 0;
                        s.done++;
                        mStopIfKilled = true;
                    }
                }
                mCallsStart = true;
                break;
            default:
                // onTaskRemoved's answer says nothing about the starts.
                break;
        }
    }

    /** stopService: no start is kept. False when it was not started. */
    boolean stop() {
        if (!mStarted) {
            return false;
        }
        mStarted = false;
        mPending.clear();
        mDelivered.clear();
        return true;
    }

    /**
     * stopSelf for the starts up to {@code id} (negative: for all). Whether
     * the service is stopped: not when a later start came.
     */
    boolean stopSelf(int id) {
        if (!mStarted) {
            return false;
        }
        if (id < 0) {
            return stop();
        }
        mDelivered.removeIf(s -> s.id <= id);
        return id == mLastId && stop();
    }

    /**
     * The service's process ended at {@code now}; {@code bound}: a client
     * keeps it with {@code BIND_AUTO_CREATE}. How long to wait before it is
     * brought up again, or {@link #NEVER}; the starts that are delivered
     * again are pending then. What is pending already (a start that came
     * after the end) stays so.
     */
    long died(Cause cause, boolean bound, long now) {
        if (cause == Cause.STOPPED || cause == Cause.CLOSED) {
            stop();
            if (cause == Cause.STOPPED || !bound) {
                return NEVER;
            }
        }
        List<Start<I>> again = new ArrayList<>();
        boolean canceled = false;
        for (Start<I> s : mDelivered) {
            if (s.intent == null) {
                continue;
            }
            if (s.deliveries < MAX_DELIVERIES && s.done < MAX_DONE) {
                again.add(s);
            } else {
                canceled = true;
            }
        }
        mDelivered.clear();
        mPending.addAll(0, again);
        mCallStart = mCallsStart;
        if (mStarted && (mStopIfKilled || canceled) && mPending.isEmpty()) {
            stop();
        }
        if (!mStarted && !bound) {
            return NEVER;
        }
        mDelay = mDelay == 0 || now > mRestartedAt + Math.max(RESET_MS, 2 * mDelay)
                ? FIRST_DELAY_MS : 2 * mDelay;
        return mDelay;
    }

    /** The service was brought up again at {@code now}. */
    void restarted(long now) {
        mRestartedAt = now;
    }

    /** When packages' processes crashed. Not thread safe. */
    static final class Crashes {
        private final Map<String, Long> mLast = new HashMap<>();

        /**
         * A process of {@code packageName} crashed at {@code now}; whether
         * it is the second time in {@link #CRASH_WINDOW_MS}.
         */
        boolean again(String packageName, long now) {
            Long last = mLast.put(packageName, now);
            return last != null && now - last < CRASH_WINDOW_MS;
        }
    }
}
