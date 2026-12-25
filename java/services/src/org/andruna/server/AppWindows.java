package org.andruna.server;

import java.util.HashMap;
import java.util.Map;
import java.util.TreeMap;
import java.util.function.IntPredicate;

/**
 * The windows of the app processes and which one an activity gets (ADR
 * 0270). A window has a number within one run of its process: the first one
 * comes with the process, further ones are opened for tasks and count up, and
 * no number is used again in the run.
 *
 * <p>Not synchronized: {@link ActivityTaskManagerService} calls it under its
 * lock. Plain Java, so the host tests run it.
 */
final class AppWindows {
    /** The window sysd gives a process with its start. */
    static final int FIRST = 1;
    /** No window yet: an activity that waits for its process. */
    static final int NONE = 0;
    /** How many windows a process may have at a time. */
    static final int MAX = 8;
    /** The highest number: surface ids have 11 bits for it (docs/decisions/0270). */
    static final int MAX_NUMBER = 2047;

    private enum State {
        /** sysd was asked for it. */
        OPENING,
        OPEN,
        /** The user closed it: its activities finish. */
        CLOSING
    }

    private static final class Process {
        /** Those that are not given up, by number. */
        final TreeMap<Integer, State> windows = new TreeMap<>();
        int last = FIRST;
    }

    /** What {@link #choose} says. */
    static final class Choice {
        final int window;
        /** It is a new one, which sysd has to open. */
        final boolean open;

        Choice(int window, boolean open) {
            this.window = window;
            this.open = open;
        }
    }

    private final Map<Integer, Process> mProcesses = new HashMap<>();
    /** How many windows the user closed, and the number of each process's last one. */
    private long mCloses;
    private final Map<ProcessKey, Long> mLastClose = new HashMap<>();

    /** The process {@code pid} has its first window: with its start, or again. */
    void first(int pid) {
        mProcesses.computeIfAbsent(pid, p -> new Process()).windows.put(FIRST, State.OPEN);
    }

    /** The process {@code pid} ended. */
    void ended(int pid) {
        mProcesses.remove(pid);
    }

    private State state(int pid, int window) {
        Process p = mProcesses.get(pid);
        return p != null ? p.windows.get(window) : null;
    }

    /** Whether the process has the window: it was not given up. */
    boolean has(int pid, int window) {
        return state(pid, window) != null;
    }

    /** Whether the process has any window. */
    boolean any(int pid) {
        Process p = mProcesses.get(pid);
        return p != null && !p.windows.isEmpty();
    }

    /** Whether the process has another window than {@code window}. */
    boolean others(int pid, int window) {
        Process p = mProcesses.get(pid);
        return p != null && p.windows.size() > (p.windows.containsKey(window) ? 1 : 0);
    }

    /** Whether activities can start in the window: it is open, or opens. */
    boolean usable(int pid, int window) {
        State s = state(pid, window);
        return s == State.OPEN || s == State.OPENING;
    }

    /** Whether activities can start in some window of the process. */
    boolean usable(int pid) {
        Process p = mProcesses.get(pid);
        return p != null && (p.windows.containsValue(State.OPEN)
                || p.windows.containsValue(State.OPENING));
    }

    boolean opening(int pid, int window) {
        return state(pid, window) == State.OPENING;
    }

    boolean closing(int pid, int window) {
        return state(pid, window) == State.CLOSING;
    }

    /** sysd opened the window; false when nobody waits for it any more. */
    boolean opened(int pid, int window) {
        if (!opening(pid, window)) {
            return false;
        }
        mProcesses.get(pid).windows.put(window, State.OPEN);
        return true;
    }

    /** The user closed the window; false when it is closing or gone already. */
    boolean close(int pid, int window) {
        if (!usable(pid, window)) {
            return false;
        }
        mProcesses.get(pid).windows.put(window, State.CLOSING);
        return true;
    }

    /** The user closed a window of the process {@code key}. */
    void userClosed(ProcessKey key) {
        mLastClose.put(key, ++mCloses);
    }

    /** The number of the last window the user closed, for what they start from here on. */
    long closes() {
        return mCloses;
    }

    /** Whether the user closed a window of {@code key} after {@code number} ({@link #closes}). */
    boolean closedSince(ProcessKey key, long number) {
        return mLastClose.getOrDefault(key, 0L) > number;
    }

    /**
     * The window has nothing to show: it is given up, unless an activity
     * came into it since that was looked at. {@code running} as for
     * {@link #choose}. False when it stays or is gone already.
     */
    boolean giveUpEmpty(int pid, int window, IntPredicate running) {
        return !running.test(window) && giveUp(pid, window);
    }

    /** The window goes, or did not open; false when it is gone already. */
    boolean giveUp(int pid, int window) {
        Process p = mProcesses.get(pid);
        return p != null && p.windows.remove(window) != null;
    }

    /**
     * sysd closed the window {@code window}. False when it is gone already
     * (it was given up), and when it is no window the user closed, or the
     * last one: the process ends then, and its end is what counts.
     */
    boolean closed(int pid, int window) {
        return closing(pid, window) && mProcesses.get(pid).windows.size() > 1
                && giveUp(pid, window);
    }

    /**
     * The window for an activity that comes into the process {@code pid},
     * which has one that is usable.
     *
     * @param mate the window of its task's other activities in the process, or
     *         {@link #NONE}
     * @param several whether the app's tasks have windows of their own
     * @param opaque whether the activity covers its window
     * @param source the window of the activity that starts it when that is in
     *         the same process, else {@link #NONE}
     * @param front the process's window the user was in last, or {@link #NONE}
     * @param running whether a window has an activity that does not finish
     */
    Choice choose(int pid, int mate, boolean several, boolean opaque, int source, int front,
            IntPredicate running) {
        if (usable(pid, mate)) {
            return new Choice(mate, false);
        }
        Process p = mProcesses.get(pid);
        for (int n : p.windows.keySet()) {
            if (usable(pid, n) && !running.test(n)) {
                return new Choice(n, false);
            }
        }
        boolean alone = several && (opaque || !usable(pid, source));
        if (alone && p.windows.size() < MAX && p.last < MAX_NUMBER) {
            p.windows.put(++p.last, State.OPENING);
            return new Choice(p.last, true);
        }
        return new Choice(shared(pid, source, front), false);
    }

    /**
     * A window of the process that can take another task: {@code source}, else
     * {@code front}, else the first one that is usable; {@link #NONE} without
     * one.
     */
    int shared(int pid, int source, int front) {
        if (usable(pid, source)) {
            return source;
        }
        if (usable(pid, front)) {
            return front;
        }
        Process p = mProcesses.get(pid);
        if (p != null) {
            for (int n : p.windows.keySet()) {
                if (usable(pid, n)) {
                    return n;
                }
            }
        }
        return NONE;
    }
}
