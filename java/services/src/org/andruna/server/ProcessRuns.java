package org.andruna.server;

import java.util.HashMap;
import java.util.Map;

/**
 * The runs of app processes that attached, by process id: whose the calls and
 * the replies about a process are (ADR 0262). Plain Java, so the host tests
 * run it.
 */
final class ProcessRuns {
    private static final class Entry {
        final ProcessRun run;
        final long seq;

        Entry(ProcessRun run, long seq) {
            this.run = run;
            this.seq = seq;
        }
    }

    private final Map<Integer, Entry> mByPid = new HashMap<>();

    /** The process of the launch {@code seq} attached. */
    synchronized void attached(ProcessRun run, long seq) {
        mByPid.put(run.pid, new Entry(run, seq));
    }

    /** The process of {@code seq} ended; a later one can have its id already. */
    synchronized void ended(int pid, long seq) {
        Entry e = mByPid.get(pid);
        if (e != null && e.seq == seq) {
            mByPid.remove(pid);
        }
    }

    /** The run whose process id is {@code pid}, or null. */
    synchronized ProcessRun of(int pid) {
        Entry e = mByPid.get(pid);
        return e != null ? e.run : null;
    }

    /** Whether a process of {@code packageName} runs. */
    synchronized boolean runs(String packageName) {
        return mByPid.values().stream()
                .anyMatch(e -> e.run.key.packageName.equals(packageName));
    }
}
