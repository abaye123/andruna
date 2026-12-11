package org.andruna.server;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * The one thread that writes the files the services keep (ADR 0204). A
 * write waits for the disk, for seconds when it is busy, and the threads
 * that change the state (the control thread, Binder threads under a
 * service's lock, the main thread) must not: launches, window changes and
 * resets wait behind them.
 *
 * <p>Each {@link StateFile} has at most one write waiting, and what it
 * writes is taken when its turn comes, so the newest state wins and an
 * older one is never written after it. A state that is written is kept
 * beside its file; the {@link StateSettler} replaces the file with it, and
 * no method here waits for that. Plain Java, so the host test runs it.
 */
final class StateWriter {
    /** The system server's. */
    static final StateWriter SYSTEM = new StateWriter("state-writer");

    private static final long RETRY_MS = 1_000;
    private static final long MAX_RETRY_MS = 60_000;

    private final String mName;
    private final StateSettler mSettler;
    /** What waits, in order; guarded by itself, as everything below. */
    private final Map<Object, Runnable> mWaiting = new LinkedHashMap<>();
    /** Files whose last write failed, with the content they still need. */
    private final Map<StateFile, StateFile.Content> mFailed = new HashMap<>();
    /** {@link #whenKept} calls that wait for a failed write to succeed. */
    private final List<Runnable> mUnkept = new ArrayList<>();
    /** After this time failed writes are tried again; longer after each time. */
    private long mRetryMs = RETRY_MS;
    private boolean mWriting;
    private boolean mStarted;

    StateWriter(String name) {
        mName = name;
        mSettler = new StateSettler(name + "-settler");
    }

    /** Puts what this writer kept in the files' place. */
    StateSettler settler() {
        return mSettler;
    }

    /**
     * {@code file} gets {@code content}, in place of a write of it that
     * still waits. {@code content} is called on the writer's thread and may
     * take its service's lock.
     */
    void write(StateFile file, StateFile.Content content) {
        synchronized (mWaiting) {
            // A write that waits keeps its place.
            mWaiting.put(file, () -> {
                boolean ok = file.keep(content);
                synchronized (mWaiting) {
                    if (ok) {
                        mFailed.remove(file);
                        mRetryMs = RETRY_MS;
                    } else {
                        mFailed.put(file, content);
                    }
                }
            });
            wake();
        }
    }

    private void wake() {
        if (!mStarted) {
            mStarted = true;
            Thread t = new Thread(this::run, mName);
            t.setDaemon(true);
            t.start();
        }
        mWaiting.notifyAll();
    }

    /** Calls {@code then} on the writer's thread after every write asked for so far. */
    void after(Runnable then) {
        synchronized (mWaiting) {
            mWaiting.put(new Object(), then);
            wake();
        }
    }

    /**
     * Calls {@code then} on the writer's thread once everything asked for
     * so far is on disk; after a failed write, once no file has one.
     */
    void whenKept(Runnable then) {
        after(() -> {
            synchronized (mWaiting) {
                mUnkept.add(then);
            }
        });
    }

    /**
     * Waits until nothing is left to write, {@code ms} at most; failed
     * writes are tried once more. True when every file is written. Not
     * called with a service's lock held: the writer may need it.
     */
    boolean flush(long ms) {
        long end = System.nanoTime() + ms * 1_000_000;
        synchronized (mWaiting) {
            retry();
            while (mWriting || !mWaiting.isEmpty()) {
                long left = (end - System.nanoTime()) / 1_000_000;
                if (left <= 0) {
                    return false;
                }
                try {
                    mWaiting.wait(left);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    return false;
                }
            }
            return mFailed.isEmpty();
        }
    }

    /** As {@link #flush}, until the files themselves have it (for tests). */
    boolean flushFiles(long ms) {
        long end = System.nanoTime() + ms * 1_000_000;
        try {
            return flush(ms) && mSettler.await((end - System.nanoTime()) / 1_000_000);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return false;
        }
    }

    /** The failed writes wait again, after those that wait. */
    private void retry() {
        new HashMap<>(mFailed).forEach((file, content) -> {
            if (!mWaiting.containsKey(file)) {
                write(file, content);
            }
        });
    }

    private void run() {
        while (true) {
            List<Runnable> next = new ArrayList<>();
            synchronized (mWaiting) {
                if (mFailed.isEmpty() && !mUnkept.isEmpty()) {
                    next.addAll(mUnkept);
                    mUnkept.clear();
                } else {
                    mWriting = false;
                    mWaiting.notifyAll();
                    while (mWaiting.isEmpty()) {
                        try {
                            mWaiting.wait(mFailed.isEmpty() ? 0 : mRetryMs);
                        } catch (InterruptedException e) {
                            // Nobody interrupts this thread to end it.
                        }
                        if (mWaiting.isEmpty()) {
                            mRetryMs = Math.min(2 * mRetryMs, MAX_RETRY_MS);
                            retry();
                        }
                    }
                    next.add(mWaiting.remove(mWaiting.keySet().iterator().next()));
                    mWriting = true;
                }
            }
            for (Runnable r : next) {
                try {
                    r.run();
                } catch (RuntimeException e) {
                    System.err.println(mName + ": " + e);
                }
            }
        }
    }
}
