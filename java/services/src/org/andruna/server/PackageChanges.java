package org.andruna.server;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import java.util.function.LongSupplier;

/**
 * When {@code ACTION_PACKAGE_CHANGED} goes out after components or a whole
 * package were enabled or disabled, as Android's PackageManagerService does
 * it: at once for a change without {@code DONT_KILL_APP} (the package's
 * processes end with it), and gathered for a moment for one with it:
 * {@link #DELAY_MS}, or {@link #STARTUP_DELAY_MS} in the first
 * {@link #STARTUP_MS} of the system server. A change sent at once drops the
 * package's gathered ones. Plain Java, so the host tests run it.
 */
public final class PackageChanges {
    public static final long DELAY_MS = 1_000;
    public static final long STARTUP_DELAY_MS = 10_000;
    public static final long STARTUP_MS = 60_000;

    /** Sends the broadcast, and ends the package's processes first. */
    public interface Host {
        /**
         * {@code names}: the class names that changed, and the package's
         * own name when the whole package did. Without {@code dontKill} the
         * package's processes end before the broadcast is sent.
         */
        void changed(String packageName, List<String> names, boolean dontKill);
    }

    private final Host mHost;
    private final LongSupplier mUptime;
    private final long mStart;
    /** Gathered changes: names by package. */
    private final Map<String, List<String>> mPending = new LinkedHashMap<>();
    private boolean mScheduled;
    private final ScheduledExecutorService mTimer = Executors.newSingleThreadScheduledExecutor(
            r -> {
                Thread t = new Thread(r, "package-changes");
                t.setDaemon(true);
                return t;
            });

    /** {@code uptime}: a clock in milliseconds; the system server starts now. */
    public PackageChanges(Host host, LongSupplier uptime) {
        mHost = host;
        mUptime = uptime;
        mStart = uptime.getAsLong();
    }

    /** How long a gathered change waits when made {@code sinceStart} ms after the start. */
    static long delay(long sinceStart) {
        return sinceStart > STARTUP_MS ? DELAY_MS : STARTUP_DELAY_MS;
    }

    /**
     * Changes made by one call: {@code now} without {@code DONT_KILL_APP},
     * {@code later} with it, each the names by package.
     */
    public void changed(Map<String, List<String>> now, Map<String, List<String>> later) {
        synchronized (this) {
            for (String pkg : now.keySet()) {
                mPending.remove(pkg);
            }
            for (Map.Entry<String, List<String>> e : later.entrySet()) {
                List<String> names = mPending.computeIfAbsent(e.getKey(), k -> new ArrayList<>());
                for (String n : e.getValue()) {
                    if (!names.contains(n)) {
                        names.add(n);
                    }
                }
            }
            if (!later.isEmpty() && !mScheduled) {
                mScheduled = true;
                mTimer.schedule(this::sendPending, delay(mUptime.getAsLong() - mStart),
                        TimeUnit.MILLISECONDS);
            }
        }
        now.forEach((pkg, names) -> mHost.changed(pkg, names, false));
    }

    /** Forgets the gathered changes of a package that was uninstalled. */
    public synchronized void forgetPackage(String packageName) {
        mPending.remove(packageName);
    }

    /** Sends what was gathered (the timer does). */
    void sendPending() {
        Map<String, List<String>> send;
        synchronized (this) {
            mScheduled = false;
            send = new LinkedHashMap<>(mPending);
            mPending.clear();
        }
        send.forEach((pkg, names) -> mHost.changed(pkg, names, true));
    }
}
