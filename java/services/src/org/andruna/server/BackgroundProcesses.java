package org.andruna.server;

import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;

/**
 * The app processes sysd started without a window for background work (a
 * broadcast to a manifest receiver, a service, a job): the activity manager
 * counts the work running in each, and when a process has had none for
 * {@link #IDLE_STOP_MS}, asks sysd to end it ({@code kill-process}), as
 * Android ends a cached process. A process with other work at that time
 * (a started or bound service, a provider another process uses) is checked
 * again after the same delay.
 * Processes with a window are not tracked while they have one: they end
 * when the user closes it, and are tracked from the time their last
 * activity finished until they get another ({@link #windowed}).
 * Plain Java, so the host tests run it.
 */
public final class BackgroundProcesses {
    /** How long a background process may stay idle before it is stopped. */
    public static final long IDLE_STOP_MS = 30_000;

    /** What the tracker asks of the activity manager. */
    public interface Host {
        /** Whether the process has other work (services, providers in use) at this time. */
        boolean otherWork(String packageName, int pid);

        /** Stops the idle process (sysd's {@code kill-process}). */
        void stop(String packageName, int pid);
    }

    private static final class Entry {
        final int pid;
        int busy;
        ScheduledFuture<?> timer;

        Entry(int pid) {
            this.pid = pid;
        }
    }

    private final Host mHost;
    private final long mIdleMs;
    private final Map<String, Entry> mEntries = new HashMap<>();
    private final ScheduledExecutorService mTimer = Executors.newSingleThreadScheduledExecutor(
            r -> {
                Thread t = new Thread(r, "background-processes");
                t.setDaemon(true);
                return t;
            });

    public BackgroundProcesses(Host host, long idleMs) {
        mHost = host;
        mIdleMs = idleMs;
    }

    /**
     * sysd started {@code pid} for background work, or it lost its window
     * with its last activity; idle until work begins.
     */
    public synchronized void started(String packageName, int pid) {
        Entry old = mEntries.remove(packageName);
        if (old != null) {
            cancel(old);
        }
        Entry e = new Entry(pid);
        mEntries.put(packageName, e);
        schedule(packageName, e);
    }

    /** Work for {@code packageName} begins (a receiver gets its broadcast). */
    public synchronized void begin(String packageName) {
        Entry e = mEntries.get(packageName);
        if (e == null) {
            return;
        }
        e.busy++;
        cancel(e);
    }

    /** Work for {@code packageName} ended (the receiver finished). */
    public synchronized void end(String packageName) {
        Entry e = mEntries.get(packageName);
        if (e == null) {
            return;
        }
        if (e.busy > 0) {
            e.busy--;
        }
        if (e.busy == 0) {
            schedule(packageName, e);
        }
    }

    /** The process {@code pid} of {@code packageName} has a window now. */
    public synchronized void windowed(String packageName, int pid) {
        died(packageName, pid);
    }

    /** The process {@code pid} of {@code packageName} ended. */
    public synchronized void died(String packageName, int pid) {
        Entry e = mEntries.get(packageName);
        if (e != null && e.pid == pid) {
            mEntries.remove(packageName);
            cancel(e);
        }
    }

    /** Whether {@code packageName}'s running process was started for background work. */
    public synchronized boolean isBackground(String packageName) {
        return mEntries.containsKey(packageName);
    }

    /** The work running in {@code packageName}'s background process; -1 when it has none such. */
    synchronized int busy(String packageName) {
        Entry e = mEntries.get(packageName);
        return e != null ? e.busy : -1;
    }

    private void schedule(String packageName, Entry e) {
        cancel(e);
        e.timer = mTimer.schedule(() -> idle(packageName, e), mIdleMs, TimeUnit.MILLISECONDS);
    }

    private static void cancel(Entry e) {
        if (e.timer != null) {
            e.timer.cancel(false);
            e.timer = null;
        }
    }

    private void idle(String packageName, Entry e) {
        synchronized (this) {
            if (mEntries.get(packageName) != e || e.busy > 0) {
                return;
            }
            e.timer = null;
        }
        // Outside the lock: the host asks the services, and stopping talks
        // to sysd.
        if (mHost.otherWork(packageName, e.pid)) {
            synchronized (this) {
                if (mEntries.get(packageName) == e && e.busy == 0 && e.timer == null) {
                    schedule(packageName, e);
                }
            }
            return;
        }
        mHost.stop(packageName, e.pid);
    }
}
