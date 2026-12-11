package org.andruna.server;

import java.util.Iterator;
import java.util.LinkedHashSet;
import java.util.Set;

/**
 * The thread that puts the states the {@link StateWriter} kept beside their
 * files in the files' place (ADR 0204). The first rename over an existing
 * file can wait 20 s; nobody waits for this thread, not even the end of the
 * system server: what it did not come to, the next one finds and finishes.
 */
final class StateSettler {
    private static final long RETRY_MS = 50;
    private static final long MAX_RETRY_MS = 60_000;

    private final String mName;
    /** What waits, in order; guarded by itself, as everything below. */
    private final Set<StateFile> mWaiting = new LinkedHashSet<>();
    private final Set<StateFile> mFailed = new LinkedHashSet<>();
    private long mRetryMs = RETRY_MS;
    private boolean mBusy;
    private boolean mStarted;

    StateSettler(String name) {
        mName = name;
    }

    /** {@code file} has a state beside it. */
    void add(StateFile file) {
        synchronized (mWaiting) {
            mWaiting.add(file);
            if (!mStarted) {
                mStarted = true;
                Thread t = new Thread(this::run, mName);
                t.setDaemon(true);
                t.start();
            }
            mWaiting.notifyAll();
        }
    }

    /** Waits until every file has its newest state, {@code ms} at most (for tests). */
    boolean await(long ms) throws InterruptedException {
        long end = System.nanoTime() + ms * 1_000_000;
        synchronized (mWaiting) {
            while (mBusy || !mWaiting.isEmpty() || !mFailed.isEmpty()) {
                long left = (end - System.nanoTime()) / 1_000_000;
                if (left <= 0) {
                    return false;
                }
                mWaiting.wait(left);
            }
            return true;
        }
    }

    private void run() {
        while (true) {
            StateFile next;
            synchronized (mWaiting) {
                mBusy = false;
                mWaiting.notifyAll();
                while (mWaiting.isEmpty()) {
                    try {
                        mWaiting.wait(mFailed.isEmpty() ? 0 : mRetryMs);
                    } catch (InterruptedException e) {
                        // Nobody interrupts this thread to end it.
                    }
                    if (mWaiting.isEmpty() && !mFailed.isEmpty()) {
                        mRetryMs = Math.min(2 * mRetryMs, MAX_RETRY_MS);
                        mWaiting.addAll(mFailed);
                        mFailed.clear();
                    }
                }
                Iterator<StateFile> i = mWaiting.iterator();
                next = i.next();
                i.remove();
                mBusy = true;
            }
            boolean ok = next.settle();
            synchronized (mWaiting) {
                if (ok) {
                    mFailed.remove(next);
                    mRetryMs = RETRY_MS;
                } else {
                    mFailed.add(next);
                }
            }
        }
    }
}
