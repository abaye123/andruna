package org.andruna.server;

import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;
import java.util.function.Consumer;

/**
 * Which app processes have a window with {@code FLAG_SECURE} (ADR 0261): sysd
 * takes no picture of such an app's task window for a problem report. sysd
 * gets {@code @andruna secure <run> <0|1>} with the process's first
 * window and at each change, and takes a picture only after a 0: what it
 * was not told counts as secure.
 *
 * <p>A window counts from when it is added until it is removed, shown or
 * not. Plain Java, so it is tested on the host (SecureWindowsTest).
 */
public final class SecureWindows {
    private final Consumer<String> mSink;
    /** The secure windows of each process that has any, by its words ({@link ProcessRun#words}). */
    private final Map<String, Set<Object>> mSecure = new HashMap<>();
    /** What sysd was told last. */
    private final Map<String, Boolean> mTold = new HashMap<>();

    /** Sends reply lines (without the prefix) to {@code sink}. */
    public SecureWindows(Consumer<String> sink) {
        mSink = sink;
    }

    /** The window {@code token} of {@code run} was added or has new attributes. */
    public synchronized void set(String run, Object token, boolean secure) {
        if (run == null) {
            return;
        }
        if (secure) {
            mSecure.computeIfAbsent(run, p -> new HashSet<>()).add(token);
        } else {
            forget(run, token);
        }
        tell(run);
    }

    /** The window is gone. */
    public synchronized void remove(String run, Object token) {
        if (run != null && forget(run, token)) {
            tell(run);
        }
    }

    /** The process ended: nothing of it is told or kept any more. */
    public synchronized void ended(String run) {
        mSecure.remove(run);
        mTold.remove(run);
    }

    private boolean forget(String run, Object token) {
        Set<Object> tokens = mSecure.get(run);
        if (tokens == null || !tokens.remove(token)) {
            return false;
        }
        if (tokens.isEmpty()) {
            mSecure.remove(run);
        }
        return true;
    }

    /** Within the lock, so that the lines leave in the order of the changes. */
    private void tell(String run) {
        boolean secure = mSecure.containsKey(run);
        Boolean told = mTold.put(run, secure);
        if (told == null || told != secure) {
            mSink.accept("secure " + run + (secure ? " 1" : " 0"));
        }
    }
}
