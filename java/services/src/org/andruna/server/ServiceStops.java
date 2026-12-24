package org.andruna.server;

import java.util.HashMap;
import java.util.Iterator;
import java.util.Map;
import java.util.Set;

/**
 * The services that were told to stop and did not say yet that their
 * {@code onDestroy} returned (Android's {@code executingServices}): until
 * then their process counts as one with a service, so that it does not end
 * in the middle. Not for ever: one that says nothing for {@link #LIMIT_MS}
 * holds its process no longer. Plain Java, so the host tests run it; its
 * owner locks.
 */
final class ServiceStops {
    /** ActiveServices.SERVICE_TIMEOUT. */
    static final long LIMIT_MS = 20_000;

    private static final class Stop {
        final int pid;
        final int uid;
        final long until;

        Stop(int pid, int uid, long until) {
            this.pid = pid;
            this.uid = uid;
            this.until = until;
        }
    }

    /** By the service's token. */
    private final Map<Object, Stop> mStops = new HashMap<>();

    /** The service {@code token} in the process {@code pid} of {@code uid} is told to stop. */
    void begin(Object token, int pid, int uid, long now) {
        mStops.put(token, new Stop(pid, uid, now + LIMIT_MS));
    }

    /** {@code uid} says that its service {@code token} was destroyed: whether it was waited for. */
    boolean done(Object token, int uid) {
        Stop s = mStops.get(token);
        if (s == null || s.uid != uid) {
            return false;
        }
        mStops.remove(token);
        return true;
    }

    /** The process {@code pid} ended. */
    void ended(int pid) {
        mStops.values().removeIf(s -> s.pid == pid);
    }

    /** The processes in which a service stops at {@code now}. */
    Set<Integer> pids(long now) {
        Set<Integer> pids = new java.util.HashSet<>();
        for (Iterator<Stop> i = mStops.values().iterator(); i.hasNext();) {
            Stop s = i.next();
            if (s.until <= now) {
                i.remove();
            } else {
                pids.add(s.pid);
            }
        }
        return pids;
    }
}
