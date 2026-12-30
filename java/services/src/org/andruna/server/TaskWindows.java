package org.andruna.server;

import android.util.Slog;

import java.util.HashMap;
import java.util.Map;

/**
 * The apps' task windows as sysd announced them (ADR 0085): one or
 * more per process that has any, by their {@link ProcessRun} (ADR 0262, ADR
 * 0270), with the compositor surface sysd handed to the app's process
 * and the window's frame and density. The frame is the app's window,
 * below the task window's title bar: it has no insets (ADR 0163). Control
 * lines:
 *
 * <pre>
 * window &lt;run&gt; &lt;surface&gt; &lt;left&gt; &lt;top&gt; &lt;width&gt; &lt;height&gt; &lt;density&gt;
 * window-closed &lt;run&gt;
 * input-channel &lt;token&gt; &lt;fd|-&gt;
 * surface &lt;token&gt; &lt;id|-&gt;
 * surface-laid-out &lt;run&gt; &lt;id&gt; &lt;width&gt; &lt;height&gt;
 * child-input &lt;token&gt; &lt;id&gt; &lt;fd&gt; | &lt;token&gt; -
 * </pre>
 *
 * A process without a window line has no task window: the window service
 * keeps its windows headless. A {@code window} line for a process that has
 * one already is a change of its frame (the user resized or moved the task
 * window, or it moved to another monitor): its windows get
 * {@code IWindow.resized} from the session that laid one of them out
 * ({@link Resizer}), as WindowManagerService reports a new frame.
 */
public final class TaskWindows {
    private static final String TAG = "AndrunaTaskWindows";

    /** One task window. Immutable: a change is a new object. */
    public static final class Window {
        public final ProcessRun run;
        public final String packageName;
        /** The compositor's surface id (the app's SurfaceControl carries it). */
        public final long surface;
        public final int left;
        public final int top;
        public final int width;
        public final int height;
        public final int density;

        Window(ProcessRun run, long surface, int left, int top, int width,
                int height, int density) {
            this.run = run;
            this.packageName = run.key.packageName;
            this.surface = surface;
            this.left = left;
            this.top = top;
            this.width = width;
            this.height = height;
            this.density = density;
        }

        @Override
        public String toString() {
            return run + " surface " + surface + " " + width + "x"
                    + height + "+" + left + "," + top + " density " + density;
        }
    }

    /** By window, whichever run of its process it is of. */
    private final Map<ProcessRun, Window> mWindows = new HashMap<>();
    private final Map<Long, Long> mInputReplies = new HashMap<>();
    private final java.util.Set<Long> mAbandoned = new java.util.HashSet<>();
    private long mNextToken = 1;

    /** The process's instance (the control reader feeds it). */
    public static final TaskWindows INSTANCE = new TaskWindows();

    TaskWindows() {}

    /** Applies a control line of this class; false when it is malformed. */
    public synchronized boolean apply(String[] w) {
        try {
            switch (w[0]) {
                case "window": {
                    if (w.length != 10) {
                        return false;
                    }
                    Window win = new Window(ProcessRun.parse(w, 1), Long.parseLong(w[4]),
                            Integer.parseInt(w[5]), Integer.parseInt(w[6]),
                            Integer.parseInt(w[7]), Integer.parseInt(w[8]),
                            Integer.parseInt(w[9]));
                    if (win.width <= 0 || win.height <= 0 || win.density <= 0) {
                        return false;
                    }
                    Window old = mWindows.put(win.run.anyRun(), win);
                    Slog.i(TAG, "task window: " + win);
                    notifyAll();
                    if (old != null && !old.run.equals(win.run)) {
                        closed(old);
                    } else if (old != null && old.surface == win.surface
                            && !sameFrame(old, win)) {
                        resized(win);
                    }
                    return true;
                }
                case "window-closed": {
                    if (w.length != 4) {
                        return false;
                    }
                    Window old = get(ProcessRun.parse(w, 1));
                    if (old != null) {
                        mWindows.remove(old.run.anyRun());
                        closed(old);
                    }
                    notifyAll();
                    return true;
                }
                case "surface": {
                    if (w.length != 3) {
                        return false;
                    }
                    long token = Long.parseLong(w[1]);
                    long id = w[2].equals("-") ? -1 : Long.parseLong(w[2]);
                    ProcessRun run = mSurfaceRuns.remove(token);
                    if (mAbandonedSurfaces.remove(token)) {
                        // The request timed out: nobody draws into it.
                        if (id >= 0 && run != null) {
                            removeSurface(run, id);
                        }
                        return true;
                    }
                    mSurfaceReplies.put(token, id);
                    notifyAll();
                    return true;
                }
                case "surface-laid-out": {
                    if (w.length != 7) {
                        return false;
                    }
                    ProcessRun run = ProcessRun.parse(w, 1);
                    long id = Long.parseLong(w[4]);
                    int width = Integer.parseInt(w[5]);
                    int height = Integer.parseInt(w[6]);
                    Window win = get(run);
                    Resizer resizer = mResizers.get(run);
                    if (win != null && resizer != null) {
                        resizer.laidOut(win, id, width, height);
                    }
                    return true;
                }
                case "child-input": {
                    if (w.length != 3 && w.length != 4) {
                        return false;
                    }
                    long token = Long.parseLong(w[1]);
                    long[] channel = w.length == 4
                            ? new long[] {Long.parseLong(w[2]), Long.parseLong(w[3])} : null;
                    ProcessRun run = mChildInputRuns.remove(token);
                    if (mAbandonedChildInputs.remove(token)) {
                        // The request timed out: nobody takes the channel.
                        if (channel != null) {
                            closeQuietly(channel[1]);
                            if (run != null) {
                                removeChildInput(run, channel[0]);
                            }
                        }
                        return true;
                    }
                    mChildInputReplies.put(token, channel != null ? channel : new long[0]);
                    notifyAll();
                    return true;
                }
                case "input-channel": {
                    if (w.length != 3) {
                        return false;
                    }
                    long token = Long.parseLong(w[1]);
                    long handle = w[2].equals("-") ? -1 : Long.parseLong(w[2]);
                    if (mAbandoned.remove(token)) {
                        // The request timed out: nobody takes the handle.
                        closeQuietly(handle);
                        return true;
                    }
                    mInputReplies.put(token, handle);
                    notifyAll();
                    return true;
                }
                default:
                    return false;
            }
        } catch (NumberFormatException e) {
            return false;
        }
    }

    /**
     * The surface of {@code w} went with it: the next window's is free for
     * the first that asks, also while one of the last is not removed yet.
     */
    private void closed(Window w) {
        mSurfaceOwners.remove(w.run);
        mResizers.remove(w.run);
        mNextZ.remove(w.run);
    }

    static boolean sameFrame(Window a, Window b) {
        return a.left == b.left && a.top == b.top && a.width == b.width
                && a.height == b.height && a.density == b.density;
    }

    /**
     * Reports a task window's new frame to its windows. {@code window} is the
     * one that draws into its main surface; null while none does (all have
     * surfaces of their own, ADR 0108).
     */
    public interface Resizer {
        void resized(android.os.IBinder window, Window w);

        /** The surface {@code id} of another window has the size {@link #layoutSurface} gave. */
        void laidOut(Window w, long id, int width, int height);
    }

    /** The window (IWindow binder) that draws into each task window's surface. */
    private final Map<ProcessRun, android.os.IBinder> mSurfaceOwners = new HashMap<>();
    /** Who lays out each task window's windows. */
    private final Map<ProcessRun, Resizer> mResizers = new HashMap<>();

    /** {@code resizer} lays out windows of {@code run}: it hears of its later frames. */
    public synchronized void reportTo(ProcessRun run, Resizer resizer) {
        if (get(run) != null) {
            mResizers.put(run, resizer);
        }
    }

    /**
     * Gives the surface of the task window of {@code run} to {@code window} if no other window has
     * it; true when {@code window} has it.
     */
    public synchronized boolean claimSurface(ProcessRun run, android.os.IBinder window) {
        android.os.IBinder owner = mSurfaceOwners.get(run);
        if (owner != null && owner != window && owner.isBinderAlive()) {
            return false;
        }
        mSurfaceOwners.put(run, window);
        return true;
    }

    /** The window was removed: its surface is free again. */
    public synchronized void releaseSurface(android.os.IBinder window) {
        mSurfaceOwners.values().removeIf(o -> o == window);
    }

    /** The insets of the task window of {@code run} changed: its windows are laid out again. */
    public synchronized void insetsChanged(ProcessRun run) {
        Window w = get(run);
        if (w != null) {
            resized(w);
        }
    }

    /** Called with this object locked; the report is a oneway call. */
    private void resized(Window w) {
        Resizer resizer = mResizers.get(w.run);
        if (resizer == null) {
            return;
        }
        android.os.IBinder owner = mSurfaceOwners.get(w.run);
        try {
            resizer.resized(owner != null && owner.isBinderAlive() ? owner : null, w);
        } catch (RuntimeException e) {
            Slog.w(TAG, "resize not reported to " + w.packageName, e);
        }
    }

    /** The task window of {@code run}, or null (headless, also for a null run). */
    public synchronized Window get(ProcessRun run) {
        Window w = run != null ? mWindows.get(run.anyRun()) : null;
        return w != null && w.run.equals(run) ? w : null;
    }

    /** The first task window of the process {@code pid}, or null. */
    public synchronized Window of(int pid) {
        Window first = null;
        for (Window w : mWindows.values()) {
            if (w.run.pid == pid && (first == null || w.run.window < first.run.window)) {
                first = w;
            }
        }
        return first;
    }

    /** The task window {@code run}, whichever run of its process it is of, or null. */
    public synchronized Window current(ProcessRun run) {
        return mWindows.get(run.anyRun());
    }

    /**
     * Asks sysd for the task window's InputChannel (ADR 0086) and waits up
     * to {@code timeoutMs} for it: the value of the pipe handle sysd
     * duplicated into this process (opened with
     * {@link InputChannels#fromHandle}, ADR 0089), after the token that
     * names the channel ({@link InputFocus}); null without one.
     */
    public long[] requestInputChannel(ProcessRun run, long timeoutMs) {
        long token;
        synchronized (this) {
            token = mNextToken++;
        }
        Control.reply("input-channel " + token + " " + run.words());
        long end = System.currentTimeMillis() + timeoutMs;
        long handle;
        synchronized (this) {
            while (!mInputReplies.containsKey(token)) {
                long left = end - System.currentTimeMillis();
                if (left <= 0) {
                    Slog.w(TAG, "no input channel for " + run + " in " + timeoutMs
                            + " ms");
                    mAbandoned.add(token);
                    return null;
                }
                try {
                    wait(left);
                } catch (InterruptedException e) {
                    mAbandoned.add(token);
                    return null;
                }
            }
            handle = mInputReplies.remove(token);
        }
        return handle > 0 ? new long[] {token, handle} : null;
    }

    private final Map<Long, long[]> mChildInputReplies = new HashMap<>();
    private final Map<Long, ProcessRun> mChildInputRuns = new HashMap<>();
    private final java.util.Set<Long> mAbandonedChildInputs = new java.util.HashSet<>();

    /**
     * Asks sysd for an InputChannel for another window of {@code
     * run} (ADR 0108) and waits up to {@code timeoutMs}: the
     * channel's id and the value of the pipe handle sysd duplicated into
     * this process ({@link InputChannels#fromHandle}), or null.
     */
    public long[] requestChildInput(ProcessRun run, long timeoutMs) {
        long token;
        synchronized (this) {
            token = mNextToken++;
            mChildInputRuns.put(token, run);
        }
        Control.reply("child-input " + token + " " + run.words());
        long end = System.currentTimeMillis() + timeoutMs;
        synchronized (this) {
            while (!mChildInputReplies.containsKey(token)) {
                long left = end - System.currentTimeMillis();
                if (left <= 0) {
                    Slog.w(TAG, "no child input channel for " + run + " in "
                            + timeoutMs + " ms");
                    mAbandonedChildInputs.add(token);
                    return null;
                }
                try {
                    wait(left);
                } catch (InterruptedException e) {
                    mAbandonedChildInputs.add(token);
                    return null;
                }
            }
            long[] r = mChildInputReplies.remove(token);
            return r.length == 2 ? r : null;
        }
    }

    /** Input flags of {@link #bindChildInput} (child_input.rs). */
    public static final int CHILD_TOUCH_MODAL = 1;
    public static final int CHILD_FOCUSABLE = 2;
    public static final int CHILD_WATCH_OUTSIDE = 4;

    /**
     * Places a channel from {@link #requestChildInput}: its window's
     * {@code frame} relative to the task window, the surface it draws into
     * and its input flags.
     */
    public void bindChildInput(ProcessRun run, long id, long surface,
            android.graphics.Rect frame, int flags) {
        Control.reply("child-input-bind " + run.words() + " " + id + " " + surface + " "
                + frame.left + " " + frame.top + " " + frame.width() + " " + frame.height()
                + " " + Integer.toHexString(flags));
    }

    /**
     * Takes a channel from {@link #requestChildInput} out of input while its
     * window is hidden; {@link #bindChildInput} places it again.
     */
    public void hideChildInput(ProcessRun run, long id) {
        Control.reply("child-input-hide " + run.words() + " " + id);
    }

    /** Removes a channel from {@link #requestChildInput}. */
    public void removeChildInput(ProcessRun run, long id) {
        Control.reply("child-input-remove " + run.words() + " " + id);
    }

    private final Map<Long, Long> mSurfaceReplies = new HashMap<>();
    private final Map<Long, ProcessRun> mSurfaceRuns = new HashMap<>();
    private final java.util.Set<Long> mAbandonedSurfaces = new java.util.HashSet<>();
    private final Map<ProcessRun, Integer> mNextZ = new HashMap<>();

    /**
     * The z order of a new window of {@code run} above its others
     * (ADR 0108): windows shown later are above, as Android stacks the
     * dialogs and popups of a task by when they were added.
     */
    public synchronized int nextZ(ProcessRun run) {
        int z = mNextZ.getOrDefault(run, ActivityOrder.STEP);
        mNextZ.put(run, z + ActivityOrder.STEP);
        return z;
    }

    /**
     * Asks sysd for a surface for another window of {@code run} in
     * its task window (ADR 0108), at z order {@code z} and {@code frame}
     * relative to the task window's frame; {@code translucent} when the
     * window's pixel format has alpha (what is below shows through). Waits
     * up to {@code timeoutMs}. The surface's id, or -1.
     */
    public long requestSurface(ProcessRun run, int z, boolean translucent,
            android.graphics.Rect frame, long timeoutMs) {
        long token;
        synchronized (this) {
            token = mNextToken++;
            mSurfaceRuns.put(token, run);
        }
        Control.reply("surface " + token + " " + run.words() + " " + z + " "
                + (translucent ? "translucent" : "opaque") + " " + frame.left + " " + frame.top
                + " " + frame.width() + " " + frame.height());
        long end = System.currentTimeMillis() + timeoutMs;
        synchronized (this) {
            while (!mSurfaceReplies.containsKey(token)) {
                long left = end - System.currentTimeMillis();
                if (left <= 0) {
                    Slog.w(TAG, "no surface for " + run + " in " + timeoutMs + " ms");
                    mAbandonedSurfaces.add(token);
                    return -1;
                }
                try {
                    wait(left);
                } catch (InterruptedException e) {
                    mAbandonedSurfaces.add(token);
                    return -1;
                }
            }
            return mSurfaceReplies.remove(token);
        }
    }

    /** Moves or resizes a surface from {@link #requestSurface}. */
    public void layoutSurface(ProcessRun run, long id, android.graphics.Rect frame) {
        Control.reply("surface-layout " + run.words() + " " + id + " " + frame.left + " "
                + frame.top + " " + frame.width() + " " + frame.height());
    }

    /**
     * The window of a surface from {@link #requestSurface} dims what is
     * below it ({@code FLAG_DIM_BEHIND}) by {@code perMille} / 1000 (its
     * {@code dimAmount}); 0: it does not.
     */
    public void dimSurface(ProcessRun run, long id, int perMille) {
        Control.reply("surface-dim " + run.words() + " " + id + " " + perMille);
    }

    /** Removes a surface from {@link #requestSurface}. */
    public void removeSurface(ProcessRun run, long id) {
        Control.reply("surface-remove " + run.words() + " " + id);
    }

    /** Closes a handle sysd passed that nobody takes (opened, then closed). */
    private static void closeQuietly(long handle) {
        if (handle <= 0) {
            return;
        }
        try {
            android.system.Os.close(
                    Broker.openHandle(handle, android.system.OsConstants.O_RDWR));
        } catch (Exception e) {
            Slog.w(TAG, "handle " + handle + " not closed", e);
        }
    }
}
