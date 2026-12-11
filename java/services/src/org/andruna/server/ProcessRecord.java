package org.andruna.server;

import android.app.IApplicationThread;

/**
 * One attached app process, for every service that keeps something about it
 * (ADR 0187). The activity manager makes it when the process attaches and
 * says when it died.
 */
public final class ProcessRecord {
    public final String packageName;
    /** The manifest's process name; one process per package so far. */
    public final String processName;
    public final int uid;
    public final int pid;
    public final IApplicationThread thread;
    /**
     * It was sent bindApplication: calls for receivers and services may
     * follow (one-way calls to the same thread are delivered in order).
     * Guarded by the activity manager's process map.
     */
    boolean bound;
    /** It has a task window, if only a minimized one. */
    volatile boolean window;
    /** How many receivers run in it. Guarded by the activity manager's process map. */
    int receivers;
    /** The activity manager heard of its end, from sysd or by its binder's death. */
    final java.util.concurrent.atomic.AtomicBoolean ended =
            new java.util.concurrent.atomic.AtomicBoolean();
    /** Why it ended, when sysd said so before its binder died. Guarded by {@link AppServices}. */
    String cause;
    /** Its services were looked after when it died. Guarded by {@link AppServices}. */
    boolean dead;

    ProcessRecord(String packageName, String processName, int uid, int pid,
            IApplicationThread thread) {
        this.packageName = packageName;
        this.processName = processName;
        this.uid = uid;
        this.pid = pid;
        this.thread = thread;
    }

    @Override
    public String toString() {
        return packageName + " " + pid;
    }
}
