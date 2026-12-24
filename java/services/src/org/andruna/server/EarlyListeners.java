package org.andruna.server;

import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.Set;
import java.util.TreeSet;

/**
 * The task windows a UI Automation client listens to and whose process did
 * not attach yet (ADR 0269): the window opens first, and the app's process
 * says only once that somebody listens. Kept until the process attaches or
 * ends. Not thread safe. Plain Java, so the host tests run it.
 */
final class EarlyListeners {
    private static final class Early {
        final String packageName;
        /** The numbers of the windows ({@link ProcessRun#window}). */
        final Set<Integer> windows = new TreeSet<>();

        Early(String packageName) {
            this.packageName = packageName;
        }
    }

    private final int mMax;
    /** By process id, the one that was told last at the end. */
    private final Map<Integer, Early> mProcesses = new LinkedHashMap<>();

    /** @param max the most processes kept; one more takes the place of the oldest */
    EarlyListeners(int max) {
        mMax = max;
    }

    /** Somebody listens to the window, or nobody any more: the last one counts. */
    void listen(String packageName, int pid, int window, boolean on) {
        Early e = mProcesses.remove(pid);
        if (e == null || !e.packageName.equals(packageName)) {
            e = new Early(packageName);
        }
        if (on) {
            e.windows.add(window);
        } else {
            e.windows.remove(window);
        }
        if (e.windows.isEmpty()) {
            return;
        }
        if (mProcesses.size() >= mMax) {
            Iterator<Integer> oldest = mProcesses.keySet().iterator();
            oldest.next();
            oldest.remove();
        }
        mProcesses.put(pid, e);
    }

    /** The process is there: which of its windows somebody listens to. Told once. */
    Set<Integer> take(ProcessRun run) {
        Early e = mProcesses.remove(run.pid);
        return e != null && run.key.packageName.equals(e.packageName) ? e.windows : Set.of();
    }

    /** The window closed. */
    void closed(int pid, int window) {
        Early e = mProcesses.get(pid);
        if (e != null && e.windows.remove(window) && e.windows.isEmpty()) {
            mProcesses.remove(pid);
        }
    }

    /** The process ended. */
    void ended(int pid) {
        mProcesses.remove(pid);
    }
}
