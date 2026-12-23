package org.andruna.server;

/**
 * One run of an app process, as the lines of the control channel name it
 * (ADR 0262): what is said late of a run that ended is not taken for the one
 * after it. Plain Java.
 */
public final class ProcessRun {
    public final ProcessKey key;
    /** 0 in the lines of a task window whose process is not there yet. */
    public final int pid;

    public ProcessRun(ProcessKey key, int pid) {
        if (key == null) {
            throw new NullPointerException("key");
        }
        this.key = key;
        this.pid = pid;
    }

    /** The run in the words {@code w[at..at + 2]} of a line. */
    static ProcessRun parse(String[] w, int at) {
        if (w.length < at + 3) {
            throw new NumberFormatException("no process");
        }
        return new ProcessRun(new ProcessKey(w[at], w[at + 1]), Integer.parseInt(w[at + 2]));
    }

    /** {@code <package> <process> <pid>}, its words in a line. */
    public String words() {
        return key.packageName + " " + key.processName + " " + pid;
    }

    @Override
    public boolean equals(Object o) {
        return o instanceof ProcessRun && ((ProcessRun) o).pid == pid
                && ((ProcessRun) o).key.equals(key);
    }

    @Override
    public int hashCode() {
        return 31 * key.hashCode() + pid;
    }

    @Override
    public String toString() {
        return key + " " + pid;
    }
}
