package org.andruna.server;

/**
 * One run of an app process, as the lines of the control channel name it
 * (ADR 0262): what is said late of a run that ended is not taken for the one
 * after it. Where a line is about a window it also says which one of the
 * process's ({@link AppWindows}, ADR 0270). Plain Java.
 */
public final class ProcessRun {
    /** {@link AppWindows#FIRST}. */
    static final int FIRST_WINDOW = 1;

    public final ProcessKey key;
    /** 0 in the lines of a task window whose process is not there yet. */
    public final int pid;
    /** The number of the window meant; the first one also where none is. */
    public final int window;

    public ProcessRun(ProcessKey key, int pid) {
        this(key, pid, FIRST_WINDOW);
    }

    public ProcessRun(ProcessKey key, int pid, int window) {
        if (key == null) {
            throw new NullPointerException("key");
        }
        this.key = key;
        this.pid = pid;
        this.window = window;
    }

    /** The run in the words {@code w[at..at + 2]} of a line. */
    static ProcessRun parse(String[] w, int at) {
        if (w.length < at + 3) {
            throw new NumberFormatException("no process");
        }
        String id = w[at + 2];
        int slash = id.indexOf('/');
        int window = slash < 0 ? FIRST_WINDOW : Integer.parseInt(id.substring(slash + 1));
        if (slash >= 0 && window <= FIRST_WINDOW) {
            throw new NumberFormatException("window " + window);
        }
        return new ProcessRun(new ProcessKey(w[at], w[at + 1]),
                Integer.parseInt(slash < 0 ? id : id.substring(0, slash)), window);
    }

    /** The window {@code n} of the same run. */
    ProcessRun inWindow(int n) {
        return n == window ? this : new ProcessRun(key, pid, n);
    }

    /** The run itself, for lines and maps that are about the process. */
    ProcessRun process() {
        return inWindow(FIRST_WINDOW);
    }

    /** The same window of whichever run of the process. */
    ProcessRun anyRun() {
        return pid == 0 ? this : new ProcessRun(key, 0, window);
    }

    /**
     * {@code <package> <process> <pid>}, its words in a line; the last one is
     * {@code <pid>/<window>} for another window than the first.
     */
    public String words() {
        return key.packageName + " " + key.processName + " " + pid
                + (window == FIRST_WINDOW ? "" : "/" + window);
    }

    @Override
    public boolean equals(Object o) {
        return o instanceof ProcessRun && ((ProcessRun) o).pid == pid
                && ((ProcessRun) o).window == window && ((ProcessRun) o).key.equals(key);
    }

    @Override
    public int hashCode() {
        return 31 * (31 * key.hashCode() + pid) + window;
    }

    @Override
    public String toString() {
        return key + " " + pid + (window == FIRST_WINDOW ? "" : "/" + window);
    }
}
