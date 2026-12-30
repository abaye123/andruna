package org.andruna.server;

import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;

/**
 * Windows' touch keyboard as the apps' windows see it (ADR 0271): which
 * window asked for {@code WindowInsets.Type.ime()}, and what the keyboard
 * covers of a task window ({@link ProcessRun#window}). sysd is asked with
 * {@code keyboard <run> <asked> <show|hide>} and says with
 * {@code keyboard <run> <asked> <hidden|shown> <bottom>} what came of it.
 *
 * <p>An app reports only changes of what it asks for. So a window whose
 * request came to nothing, or whose keyboard the user closed, is told to let
 * go of it: its next request is heard again.
 *
 * <p>Plain Java, so it is tested on the host (TouchKeyboardTest). The host's
 * calls are made with this object locked and only send, but for
 * {@link Host#insets}, which lays windows out.
 *
 * @param <W> an app's window
 */
public final class TouchKeyboard<W> {
    /** What the window service does for this class. */
    public interface Host<W> {
        /** A line for sysd, without the prefix. */
        void send(String line);

        /** The window's own request for the keyboard changes to {@code visible}. */
        void request(W window, boolean visible);

        /** The insets of the windows of {@code run} changed. */
        void insets(ProcessRun run);

        /** The shown window of {@code run} that takes the keys, or null. */
        W focused(ProcessRun run);
    }

    /** What the keyboard covers of a task window. */
    public static final class Cover {
        public static final Cover HIDDEN = new Cover(false, 0);

        public final boolean visible;
        /** Pixels from the bottom of the task window; 0 when it floats. */
        public final int bottom;

        Cover(boolean visible, int bottom) {
            this.visible = visible;
            this.bottom = bottom;
        }

        boolean same(Cover o) {
            return visible == o.visible && bottom == o.bottom;
        }

        /** The top of the covered part of a window from {@code top} to {@code end}. */
        public int top(int top, int end) {
            return Math.max(top, end - bottom);
        }
    }

    private static final class Task<W> {
        /** The number of the last request sent, 0: none. */
        int asked;
        Cover cover = Cover.HIDDEN;
        /** The windows that ask for the keyboard, as far as they know. */
        final Set<W> wanting = new HashSet<>();
    }

    private final Host<W> mHost;
    private final Map<ProcessRun, Task<W>> mTasks = new HashMap<>();
    /** Across the tasks, so that no number comes twice. */
    private int mNumber;

    public TouchKeyboard(Host<W> host) {
        mHost = host;
    }

    /** What the keyboard covers of the task window of {@code run}. */
    public synchronized Cover cover(ProcessRun run) {
        Task<W> t = mTasks.get(run);
        return t == null ? Cover.HIDDEN : t.cover;
    }

    /** {@code window} says whether it asks for the keyboard. */
    public synchronized void requested(ProcessRun run, W window, boolean visible) {
        Task<W> t = mTasks.get(run);
        if (visible) {
            if (t == null) {
                t = new Task<>();
                mTasks.put(run, t);
            }
            if (t.wanting.add(window)) {
                ask(run, t, true);
            }
        } else if (t != null && t.wanting.remove(window) && t.wanting.isEmpty()) {
            ask(run, t, false);
        }
    }

    /**
     * {@code window} is shown and takes the keys from the others: a
     * keyboard it does not ask for closes, as Android closes it when the
     * window it is for loses the focus.
     */
    public synchronized void focused(ProcessRun run, W window) {
        Task<W> t = mTasks.get(run);
        if (t == null || t.wanting.contains(window)
                || (t.wanting.isEmpty() && !t.cover.visible)) {
            return;
        }
        letGo(t);
        ask(run, t, false);
    }

    /** {@code window} is hidden or removed. */
    public synchronized void hidden(ProcessRun run, W window) {
        Task<W> t = mTasks.get(run);
        if (t != null && t.wanting.contains(window)) {
            mHost.request(window, false);
            requested(run, window, false);
        }
    }

    /** The task window {@code run} is gone. */
    public synchronized void closed(ProcessRun run) {
        mTasks.remove(run);
    }

    /** The process of {@code run} is gone, with all its task windows. */
    public synchronized void ended(ProcessRun run) {
        mTasks.keySet().removeIf(w -> w.process().equals(run.process()));
    }

    /** A control line {@code keyboard ...}; false when it is malformed. */
    public boolean apply(String[] w) {
        if (w.length != 7) {
            return false;
        }
        int asked;
        int bottom;
        ProcessRun run;
        try {
            run = ProcessRun.parse(w, 1);
            asked = Integer.parseInt(w[4]);
            bottom = Integer.parseInt(w[6]);
        } catch (NumberFormatException e) {
            return false;
        }
        boolean visible = w[5].equals("shown");
        if ((!visible && !w[5].equals("hidden")) || bottom < 0 || (!visible && bottom != 0)) {
            return false;
        }
        if (told(run, asked, new Cover(visible, bottom))) {
            mHost.insets(run);
        }
        return true;
    }

    /** True when the insets changed. */
    private synchronized boolean told(ProcessRun run, int asked, Cover cover) {
        Task<W> t = mTasks.get(run);
        if (t == null) {
            if (!cover.visible) {
                return false;
            }
            // The user opened it before any window asked.
            t = new Task<>();
            mTasks.put(run, t);
        }
        // An answer to an earlier request says nothing of the last one.
        // The windows hear of their request before the insets: what an app
        // does when the keyboard goes must not count as asking again.
        if (asked == t.asked) {
            if (!cover.visible) {
                letGo(t);
            } else if (t.wanting.isEmpty()) {
                // The user opened it: the app can close it.
                W window = mHost.focused(run);
                if (window != null) {
                    t.wanting.add(window);
                    mHost.request(window, true);
                }
            }
        }
        boolean changed = cover.visible != t.cover.visible || cover.bottom != t.cover.bottom;
        t.cover = cover;
        return changed;
    }

    private void letGo(Task<W> t) {
        for (W window : t.wanting) {
            mHost.request(window, false);
        }
        t.wanting.clear();
    }

    private void ask(ProcessRun run, Task<W> t, boolean show) {
        t.asked = ++mNumber;
        mHost.send("keyboard " + run.words() + " " + t.asked + (show ? " show" : " hide"));
    }
}
