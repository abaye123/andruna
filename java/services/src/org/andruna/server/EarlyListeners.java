package org.andruna.server;

import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * The processes whose window a UI Automation client listens to and that did
 * not attach yet (ADR 0269): the window opens first, and the app's process
 * says only once that somebody listens. Kept until the process attaches or
 * ends. Not thread safe. Plain Java, so the host tests run it.
 */
final class EarlyListeners {
    private final int mMax;
    /** Package by process id, the oldest first. */
    private final Map<Integer, String> mPackages = new LinkedHashMap<>();

    /** @param max the most processes kept; one more takes the place of the oldest */
    EarlyListeners(int max) {
        mMax = max;
    }

    /** Somebody listens to the process, or nobody any more: the last one counts. */
    void listen(String packageName, int pid, boolean on) {
        mPackages.remove(pid);
        if (!on) {
            return;
        }
        if (mPackages.size() >= mMax) {
            Iterator<Integer> oldest = mPackages.keySet().iterator();
            oldest.next();
            oldest.remove();
        }
        mPackages.put(pid, packageName);
    }

    /** The process is there: whether somebody listens to it. Told once. */
    boolean take(ProcessRun run) {
        return run.key.packageName.equals(mPackages.remove(run.pid));
    }

    /** The process ended. */
    void ended(int pid) {
        mPackages.remove(pid);
    }
}
