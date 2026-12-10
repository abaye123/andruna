package org.andruna.server;

/**
 * How far an activity is in its life, as the system server knows it, and
 * the order of what is sent to it.
 *
 * <p>The app process executes an activity's transactions in the order they
 * are sent, and treats an item for an activity it does not have (a
 * relaunch, a configuration change, a result) as a fatal error. So such an
 * item may only go out after the launch and before the destruction. Sending
 * and the two changes hold this object's monitor, which makes that order
 * certain between the threads that send.
 *
 * <p>Finishing is final: an activity that finishes while it is created or
 * resumed still reports that it resumed (or paused, stopped) before its
 * destruction runs, and those reports do not make it alive again.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class ActivityLife {
    static final String LAUNCHING = "launching";
    static final String RESUMED = "resumed";
    static final String FINISHING = "finishing";
    static final String DESTROYED = "destroyed";

    /** Sends a transaction to the app process. */
    interface Send<E extends Exception> {
        void run() throws E;
    }

    private volatile String mState = LAUNCHING;
    private boolean mLaunched;

    /** The last state: one of the constants, or what the app reported. */
    String state() {
        return mState;
    }

    /** Neither finishing nor destroyed. */
    boolean alive() {
        String s = mState;
        return !FINISHING.equals(s) && !DESTROYED.equals(s);
    }

    /** The app reported {@code state}; false when the activity is finishing or gone. */
    synchronized boolean report(String state) {
        if (!alive()) {
            return false;
        }
        mState = state;
        return true;
    }

    /** The app destroyed the activity. */
    synchronized void destroyed() {
        mState = DESTROYED;
    }

    /** Sends the launch; only then can anything else be sent. */
    synchronized <E extends Exception> void launch(Send<E> send) throws E {
        send.run();
        mLaunched = true;
    }

    /**
     * Sends something for an activity the app has: after the launch and
     * before the destruction. False when that is not now, and nothing was
     * sent.
     */
    synchronized <E extends Exception> boolean send(Send<E> send) throws E {
        if (!mLaunched || !alive()) {
            return false;
        }
        send.run();
        return true;
    }

    /** Marks the activity as finishing and sends its destruction. */
    synchronized <E extends Exception> void finish(Send<E> send) throws E {
        if (!DESTROYED.equals(mState)) {
            mState = FINISHING;
        }
        send.run();
    }
}
