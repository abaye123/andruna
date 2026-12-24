package org.andruna.server;

import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.TimeUnit;
import java.util.function.Predicate;

/**
 * The launches sysd announced, until the process of each attaches.
 *
 * <p>sysd queues a launch's control line before it starts the process, but
 * the reader of the control channel can be behind: it applies the lines in
 * order, and one that waits for the disk holds up the rest. So a process
 * whose launch is not known yet is waited for, not refused
 * ({@link #await}).
 *
 * <p>Plain Java, so the host tests run it.
 */
final class Launches<L> {
    private static final class Entry<L> {
        final int uid;
        final L launch;

        Entry(int uid, L launch) {
            this.uid = uid;
            this.launch = launch;
        }
    }

    private final Map<Long, Entry<L>> mEntries = new HashMap<>();
    /** Uids with a process that waits: one each, so that no app holds more of the threads. */
    private final Set<Integer> mWaiting = new HashSet<>();

    synchronized void add(long seq, int uid, L launch) {
        mEntries.put(seq, new Entry<>(uid, launch));
        notifyAll();
    }

    /** The process of {@code seq} ended. Its launch when it had not attached, else null. */
    synchronized L drop(long seq) {
        Entry<L> e = mEntries.remove(seq);
        return e != null ? e.launch : null;
    }

    synchronized void dropIf(Predicate<L> p) {
        mEntries.values().removeIf(e -> p.test(e.launch));
    }

    /**
     * Takes the launch {@code seq} for a process of {@code uid} (each
     * matches one attach), waiting up to {@code timeoutMs} for its line.
     * Null when it does not come, is another uid's (which keeps it), or a
     * process of {@code uid} waits already.
     */
    synchronized L await(long seq, int uid, long timeoutMs) {
        long end = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMs);
        boolean waits = false;
        try {
            while (true) {
                Entry<L> e = mEntries.get(seq);
                if (e != null) {
                    if (e.uid != uid) {
                        return null;
                    }
                    mEntries.remove(seq);
                    return e.launch;
                }
                long left = end - System.nanoTime();
                if (left <= 0 || (!waits && !mWaiting.add(uid))) {
                    return null;
                }
                waits = true;
                // Rounded up: wait(0) has no end.
                wait(TimeUnit.NANOSECONDS.toMillis(left) + 1);
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return null;
        } finally {
            if (waits) {
                mWaiting.remove(uid);
            }
        }
    }
}
