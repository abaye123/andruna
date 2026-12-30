package org.andruna.server;

import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * The unfinished keystore operations of each app process, by the numbers
 * sysd gave them: they end with their process (ADR 0091). {@code C} is the
 * caller an operation belongs to.
 */
final class OpenOperations<C> {
    private final Map<Integer, Map<Long, C>> mByPid = new HashMap<>();

    synchronized void begun(int pid, long op, C caller) {
        mByPid.computeIfAbsent(pid, p -> new LinkedHashMap<>()).put(op, caller);
    }

    synchronized void ended(int pid, long op) {
        Map<Long, C> ops = mByPid.get(pid);
        if (ops != null && ops.remove(op) != null && ops.isEmpty()) {
            mByPid.remove(pid);
        }
    }

    /** The operations that the dead process {@code pid} left, which are forgotten. */
    synchronized Map<Long, C> died(int pid) {
        Map<Long, C> ops = mByPid.remove(pid);
        return ops == null ? Map.of() : ops;
    }
}
