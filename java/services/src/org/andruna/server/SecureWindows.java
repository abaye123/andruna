package org.andruna.server;

import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;
import java.util.function.Consumer;

/**
 * Which packages have a window with {@code FLAG_SECURE} (ADR 0261): sysd
 * takes no picture of such an app's task window for a problem report. sysd
 * gets {@code @andruna secure <package> <0|1>} with the package's first
 * window and at each change, and takes a picture only after a 0: what it
 * was not told counts as secure.
 *
 * <p>A window counts from when it is added until it is removed, shown or
 * not. Plain Java, so it is tested on the host (SecureWindowsTest).
 */
public final class SecureWindows {
    private final Consumer<String> mSink;
    /** The secure windows of each package that has any. */
    private final Map<String, Set<Object>> mSecure = new HashMap<>();
    /** What sysd was told last. */
    private final Map<String, Boolean> mTold = new HashMap<>();

    /** Sends reply lines (without the prefix) to {@code sink}. */
    public SecureWindows(Consumer<String> sink) {
        mSink = sink;
    }

    /** The window {@code token} of {@code packageName} was added or has new attributes. */
    public synchronized void set(String packageName, Object token, boolean secure) {
        if (packageName == null) {
            return;
        }
        if (secure) {
            mSecure.computeIfAbsent(packageName, p -> new HashSet<>()).add(token);
        } else {
            forget(packageName, token);
        }
        tell(packageName);
    }

    /** The window is gone. */
    public synchronized void remove(String packageName, Object token) {
        if (packageName != null && forget(packageName, token)) {
            tell(packageName);
        }
    }

    private boolean forget(String packageName, Object token) {
        Set<Object> tokens = mSecure.get(packageName);
        if (tokens == null || !tokens.remove(token)) {
            return false;
        }
        if (tokens.isEmpty()) {
            mSecure.remove(packageName);
        }
        return true;
    }

    /** Within the lock, so that the lines leave in the order of the changes. */
    private void tell(String packageName) {
        boolean secure = mSecure.containsKey(packageName);
        Boolean told = mTold.put(packageName, secure);
        if (told == null || told != secure) {
            mSink.accept("secure " + packageName + (secure ? " 1" : " 0"));
        }
    }
}
