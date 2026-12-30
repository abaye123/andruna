package org.andruna.server;

import android.app.IApplicationThread;

/**
 * One attached app process, for every service that keeps something about it
 * (ADR 0187). The activity manager makes it when the process attaches and
 * says when it died.
 */
public final class ProcessRecord implements ProcessTable.Process {
    public final String packageName;
    /** The process's name in the manifest (ADR 0262). */
    public final String processName;
    public final ProcessKey key;
    private final boolean main;
    /** The start sequence of its launch. */
    final long seq;
    /** The uid it runs as: its app's, or one of its own when it is isolated. */
    public final int uid;
    public final int appUid;
    public final int pid;
    public final IApplicationThread thread;
    /**
     * It was sent bindApplication: calls for receivers and services may
     * follow (one-way calls to the same thread are delivered in order).
     * Guarded by the activity manager's process map.
     */
    boolean bound;
    /** sysd stops its package: nothing new goes to it. Guarded by the activity manager's process map. */
    boolean stopped;
    /** It has a task window, if only a minimized one. */
    volatile boolean window;
    /**
     * The user closed the last window of its app and wants closed apps ended
     * (ADR 0291): it ends once nobody needs it.
     */
    volatile boolean closed;
    /** How many receivers run in it. Guarded by the activity manager's process map. */
    int receivers;
    /** The activity manager heard of its end, from sysd or by its binder's death. */
    final java.util.concurrent.atomic.AtomicBoolean ended =
            new java.util.concurrent.atomic.AtomicBoolean();
    /** Why it ended, when sysd said so before its binder died. Guarded by {@link AppServices}. */
    String cause;
    /** Its services were looked after when it died. Guarded by {@link AppServices}. */
    boolean dead;

    ProcessRecord(ProcessKey key, boolean main, long seq, int uid, int appUid, int pid,
            IApplicationThread thread) {
        this.key = key;
        this.main = main;
        this.seq = seq;
        this.packageName = key.packageName;
        this.processName = key.processName;
        this.uid = uid;
        this.appUid = appUid;
        this.pid = pid;
        this.thread = thread;
    }

    @Override
    public ProcessKey key() {
        return key;
    }

    @Override
    public int pid() {
        return pid;
    }

    @Override
    public boolean isMain() {
        return main;
    }

    /** It runs an isolated service ({@code android:isolatedProcess}). */
    boolean isolated() {
        return uid != appUid;
    }

    /** This run, for sysd's lines. */
    ProcessRun run() {
        return new ProcessRun(key, pid);
    }

    @Override
    public String toString() {
        return processName + " " + pid;
    }
}
