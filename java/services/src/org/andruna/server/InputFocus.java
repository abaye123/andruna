package org.andruna.server;

import java.util.HashMap;
import java.util.Map;
import java.util.function.Consumer;

/**
 * Which activity's window in each task window has the focus and gets the
 * keys, as the window manager and the input dispatcher decide it: that of
 * the topmost activity that does not finish, from when the activity can take
 * keys and its window was laid out. Until then nobody has it, and the
 * compositor keeps what the user types for the one that comes. Dialogs and
 * popups have channels of their own (ADR 0108), which take input while their
 * activity is the topmost one ({@link #covered}).
 *
 * <p>sysd hears of every change as {@code input-focus <run> <channel|->},
 * where the channel is the token of the {@code input-channel} request; it
 * takes a window it heard nothing of as {@code -}. Plain Java, so the host
 * tests run it.
 *
 * @param <T> what names an activity (its token)
 */
final class InputFocus<T> {
    /** Whether an activity can take keys. */
    enum Ready {
        /** Its window is stopped, or it has none yet. */
        NO,
        /** It resumes: only if it had the focus before. */
        AS_BEFORE,
        YES
    }

    private static final long NONE = -1;

    private static final class Window<T> {
        /** The channel of each activity's window that is laid out. */
        final Map<T, Long> shown = new HashMap<>();
        T top;
        Ready ready = Ready.NO;
        long told = NONE;
    }

    private final Map<ProcessRun, Window<T>> mWindows = new HashMap<>();
    private final Consumer<String> mSend;

    InputFocus(Consumer<String> send) {
        mSend = send;
    }

    /** The window of {@code activity} was laid out, visible. */
    synchronized void shown(ProcessRun run, T activity, long channel) {
        Window<T> w = mWindows.computeIfAbsent(run, r -> new Window<>());
        w.shown.put(activity, channel);
        tell(run, w);
    }

    /** The window of {@code activity} is hidden or gone. */
    synchronized void hidden(ProcessRun run, T activity, long channel) {
        Window<T> w = mWindows.get(run);
        // A relaunched activity's new window can come before the old one goes.
        if (w != null && w.shown.remove(activity, channel)) {
            tell(run, w);
        }
    }

    /** {@code top} is the topmost activity that does not finish, or null. */
    synchronized void top(ProcessRun run, T top, Ready ready) {
        Window<T> w = mWindows.get(run);
        if (w == null) {
            if (top == null) {
                return;
            }
            w = new Window<>();
            mWindows.put(run, w);
        }
        w.top = top;
        w.ready = ready;
        tell(run, w);
    }

    /** Whether another activity than {@code activity} is the topmost of its window. */
    synchronized boolean covered(ProcessRun run, T activity) {
        Window<T> w = mWindows.get(run);
        return w != null && w.top != null && !w.top.equals(activity);
    }

    /** The task window closed. */
    synchronized void closed(ProcessRun run) {
        mWindows.remove(run);
    }

    /** The process ended. */
    synchronized void ended(int pid) {
        mWindows.keySet().removeIf(r -> r.pid == pid);
    }

    /** Under the lock, so the lines go out in order. */
    private void tell(ProcessRun run, Window<T> w) {
        Long channel = w.top != null ? w.shown.get(w.top) : null;
        long now = channel == null || w.ready == Ready.NO
                || (w.ready == Ready.AS_BEFORE && channel != w.told) ? NONE : channel;
        if (now != w.told) {
            w.told = now;
            mSend.accept("input-focus " + run.words() + " " + (now == NONE ? "-" : now));
        }
        if (w.top == null && w.shown.isEmpty()) {
            mWindows.remove(run);
        }
    }
}
