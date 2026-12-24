package org.andruna.server;

import java.util.Collection;
import java.util.HashMap;
import java.util.Iterator;
import java.util.LinkedHashSet;
import java.util.Map;
import java.util.Set;

/**
 * The stops of packages (the user stopped the app, its data was cleared, it
 * is uninstalled or updated), as sysd counts them.
 *
 * <p>sysd numbers the stops of all packages and says each one's number
 * ({@code package-stopped}) before it ends a process. What asks for a
 * process takes the number of the last stop first ({@link #now}) and carries
 * it to sysd: a request with a smaller number than its package's last stop
 * is from before it and comes to nothing, however late it is looked at.
 * What a process of a stopped package still asks for counts as from before
 * the stop too ({@link #fromStopped}); whoever asks looks at that after
 * taking the number, so that a stop in between is seen by one of the two.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class PackageStops {
    /** How many ended processes are remembered: a call of one can be handled late. */
    static final int MAX_PIDS = 256;

    private long mNow;
    private final Map<String, Long> mLast = new HashMap<>();
    /** Each package's last stop that ended its jobs too. */
    private final Map<String, Long> mLastOfJobs = new HashMap<>();
    /** The processes that ended by a stop, the oldest first. */
    private final Set<Integer> mPids = new LinkedHashSet<>();

    /** The number of the last stop, for what is asked for from here on. */
    synchronized long now() {
        return mNow;
    }

    /** sysd counted up to {@code number} before this system server ran. */
    synchronized void known(long number) {
        mNow = Math.max(mNow, number);
    }

    /**
     * The stop {@code number} is one of {@code packageName}, whose processes
     * are {@code pids}; {@code endsJobs} when its jobs end by it
     * ({@link ServiceRestart#jobsGoOn}).
     */
    synchronized void stopped(String packageName, long number, boolean endsJobs,
            Collection<Integer> pids) {
        mNow = Math.max(mNow, number);
        mLast.merge(packageName, number, Math::max);
        if (endsJobs) {
            mLastOfJobs.merge(packageName, number, Math::max);
        }
        for (int pid : pids) {
            mPids.remove(pid);
            mPids.add(pid);
        }
        Iterator<Integer> oldest = mPids.iterator();
        while (mPids.size() > MAX_PIDS) {
            oldest.next();
            oldest.remove();
        }
    }

    /** Whether {@code packageName} was stopped after {@code asked} ({@link #now}). */
    synchronized boolean since(String packageName, long asked) {
        return mLast.getOrDefault(packageName, 0L) > asked;
    }

    /** As {@link #since}, for a stop that ended the package's jobs too. */
    synchronized boolean jobsEndedSince(String packageName, long asked) {
        return mLastOfJobs.getOrDefault(packageName, 0L) > asked;
    }

    /** Whether {@code pid} is a process that a stop ended or ends. */
    synchronized boolean fromStopped(int pid) {
        return mPids.contains(pid);
    }

    /** A new process has the id {@code pid}. */
    synchronized void attached(int pid) {
        mPids.remove(pid);
    }
}
