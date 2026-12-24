package org.andruna.server;

import java.util.function.BooleanSupplier;

/**
 * How far one activity is in its life: the state the app reported, or the
 * transition under way. {@link Lifecycle} compares it with the state it
 * wants.
 *
 * <p>The app process executes an activity's transactions in the order they
 * are sent, and treats an item for an activity it does not have (a
 * relaunch, a configuration change, a result) as a fatal error. So nothing
 * goes out before the launch or after the destruction. At most one
 * transition is under way: the next one is sent when the app reported the
 * end of the last, or when its time limit passed. A report that does not
 * end the transition under way (it comes twice, or after its limit) changes
 * nothing.
 *
 * <p>Finishing is final: an activity that finishes while it is created or
 * resumed still reports that it resumed (or paused, stopped) before its
 * destruction runs, and those reports do not make it alive again.
 *
 * <p>Changed under {@link ActivityTaskManagerService}'s lock only; its own
 * monitor lets other threads read it. Plain Java, so the host tests run it.
 */
final class ActivityLife {
    enum State {
        /** The app does not have it. */
        INITIALIZING,
        /** Its launch was sent. */
        STARTED_LAUNCH,
        RESUMING,
        RESUMED,
        PAUSING,
        PAUSED,
        STOPPING,
        STOPPED,
        /** Its destruction was sent. */
        FINISHING,
        DESTROYED
    }

    /** No time limit. */
    static final long NEVER = Long.MAX_VALUE;

    private State mState = State.INITIALIZING;
    private boolean mFinishing;
    private boolean mFresh = true;
    /** Where the transition under way ends; null when there is none. */
    private State mTarget;
    /** When the transition counts as done without a report. */
    private long mDeadline = NEVER;
    /** A relaunch was sent and {@code activityRelaunched} did not come yet. */
    private boolean mRelaunching;
    /** When it last resumed, and whether its main thread was idle since. */
    private long mResumedAt;
    private boolean mIdle;
    /** The app was told that it is the top resumed activity. */
    private boolean mTopResumed;
    /** Android starts an activity this often within a minute before it gives up. */
    static final int MAX_LAUNCHES = 3;
    static final long AGAIN_MS = 60_000;

    synchronized State state() {
        return mState;
    }

    /** It is to finish, is being destroyed for it, or was. */
    synchronized boolean finishing() {
        return mFinishing;
    }

    /** Neither finishing nor destroyed. */
    synchronized boolean alive() {
        return !mFinishing;
    }

    /** Whether it was never launched. */
    synchronized boolean fresh() {
        return mFresh;
    }

    /** Whether the app has it: after the launch and before the destruction. */
    synchronized boolean launched() {
        return mState != State.INITIALIZING && mState != State.FINISHING
                && mState != State.DESTROYED;
    }

    /** Whether no transition is under way. */
    synchronized boolean settled() {
        return mTarget == null;
    }

    /** Whether it is resumed, or on the way to it. */
    synchronized boolean resumes() {
        return mState == State.RESUMED || mTarget == State.RESUMED;
    }

    /** When the transition under way counts as done, or {@link #NEVER}. */
    synchronized long deadline() {
        return mDeadline;
    }

    /** It is to finish; false when it was finishing already. */
    synchronized boolean finish() {
        boolean first = !mFinishing;
        mFinishing = true;
        return first;
    }

    private void begin(State now, State target, long deadline) {
        mState = now;
        mTarget = target;
        mDeadline = deadline;
        mIdle = false;
    }

    private void end(long now) {
        mState = mTarget;
        mTarget = null;
        mDeadline = NEVER;
        mRelaunching = false;
        if (mState == State.RESUMED) {
            mResumedAt = now;
        }
    }

    /**
     * Sends the launch, which ends resumed or paused; only then can
     * anything else be sent. False when it finished before or was launched
     * already (nothing is sent), or when the process is gone.
     */
    synchronized boolean launch(boolean resume, BooleanSupplier send) {
        if (mFinishing || mState != State.INITIALIZING || !send.getAsBoolean()) {
            return false;
        }
        mFresh = false;
        begin(State.STARTED_LAUNCH, resume ? State.RESUMED : State.PAUSED, NEVER);
        return true;
    }

    /**
     * Sends the transition to {@code target} (resumed, paused or stopped),
     * which counts as done at {@code deadline} at the latest. False, and
     * nothing is sent, while another one is under way or when the app does
     * not have the activity.
     */
    synchronized boolean move(State target, long deadline, BooleanSupplier send) {
        if (!launched() || mTarget != null || !send.getAsBoolean()) {
            return false;
        }
        begin(target == State.RESUMED ? State.RESUMING
                : target == State.PAUSED ? State.PAUSING : State.STOPPING, target, deadline);
        return true;
    }

    /**
     * A relaunch was sent that ends resumed or paused: the new instance's
     * {@code activityRelaunched} comes before the report of its state.
     */
    synchronized void relaunching(boolean resume) {
        begin(resume ? State.RESUMING : State.PAUSING, resume ? State.RESUMED : State.PAUSED,
                NEVER);
        mRelaunching = true;
    }

    /** The app relaunched it; the report of its state follows. */
    synchronized void relaunched() {
        mRelaunching = false;
    }

    /** It became visible without being resumed, which the app does not report. */
    synchronized void started() {
        if (mState == State.STOPPED) {
            mState = State.PAUSED;
        }
    }

    /**
     * The app reported {@code state}. True when that ended the transition
     * under way; a report of anything else is late or a repetition.
     */
    synchronized boolean report(State state, long now) {
        if (mTarget != state || mRelaunching) {
            return false;
        }
        end(now);
        return true;
    }

    /**
     * Ends a transition whose time limit passed as if the app had reported
     * it; true when it did. A destruction does not end this way.
     */
    synchronized boolean expire(long now) {
        if (mTarget == null || mState == State.FINISHING || now < mDeadline) {
            return false;
        }
        end(now);
        return true;
    }

    /** Its main thread had nothing left to do after it resumed. */
    synchronized void idle() {
        mIdle = mState == State.RESUMED;
    }

    /** Whether it was idle since it resumed. */
    synchronized boolean wasIdle() {
        return mIdle;
    }

    synchronized long resumedAt() {
        return mResumedAt;
    }

    synchronized boolean topResumed() {
        return mTopResumed;
    }

    synchronized void setTopResumed(boolean top) {
        mTopResumed = top;
    }

    /**
     * Sends its destruction, also while a transition is under way (the app
     * ends that one first). False, and nothing is sent, when the app does
     * not have it, its destruction was sent before, or the process is gone.
     */
    synchronized boolean destroy(long deadline, BooleanSupplier send) {
        if (!launched() || !send.getAsBoolean()) {
            return false;
        }
        begin(State.FINISHING, State.DESTROYED, deadline);
        mTopResumed = false;
        return true;
    }

    /**
     * Its process ended. True when it is to be launched in a new one: the
     * app was given it, or it waited for that, and never said that it
     * resumed (Android keeps such an activity, as nothing of it was lost).
     * {@link Losses} says how often.
     */
    synchronized boolean startAgain() {
        boolean unanswered = mState == State.STARTED_LAUNCH
                || (mState == State.INITIALIZING && mFresh);
        if (mFinishing || !unanswered) {
            return false;
        }
        destroyed();
        mFresh = true;
        return true;
    }

    /**
     * Whether a process that ended for sysd's {@code word}
     * ({@code process-exit}) ended itself, or another process of its app
     * ended it: only then does what it did not get to start start again.
     */
    static boolean startsAgain(String word) {
        return word.equals("exit") || word.equals("signal");
    }

    /**
     * How often in a row processes ended before they started an activity, by
     * process name: the app may make a new activity each time. Not
     * thread-safe.
     */
    static final class Losses<K> {
        private static final class Loss {
            int times;
            long at;
        }

        private final java.util.Map<K, Loss> mLosses = new java.util.HashMap<>();

        /**
         * A process {@code key} ended so. False when it was the one number
         * {@link #MAX_LAUNCHES}, each within {@link #AGAIN_MS} of the last.
         */
        boolean again(K key, long now) {
            mLosses.values().removeIf(l -> now - l.at >= AGAIN_MS);
            Loss l = mLosses.computeIfAbsent(key, k -> new Loss());
            l.times++;
            l.at = now;
            return l.times < MAX_LAUNCHES;
        }

        /** An activity of {@code key} came up. */
        void resumed(K key) {
            mLosses.remove(key);
        }
    }

    /**
     * The app destroyed it, its process ended, or it was never created. One
     * that does not finish can be launched again.
     */
    synchronized void destroyed() {
        begin(mFinishing ? State.DESTROYED : State.INITIALIZING, null, NEVER);
        mRelaunching = false;
        mTopResumed = false;
    }
}
