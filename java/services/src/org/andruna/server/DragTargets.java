package org.andruna.server;

import java.util.ArrayList;
import java.util.List;
import java.util.function.Predicate;

/**
 * One drag over one app's windows, from outside (ADR 0241) or its own (ADR
 * 0274), by the rules of Android's DragState and DragDropController: which
 * windows hear what, and whose answers count.
 *
 * <ul>
 * <li>Every shown window that may hear of the drag (an app's own is for its
 *     source only, unless the app says otherwise) hears that it started,
 *     once, also one that is shown while the drag goes on; the position is
 *     relative to it and may be outside.</li>
 * <li>The window touch input at the position would go to hears where the
 *     drag is, if it heard of the start; when that window changes or the
 *     drag leaves, the last one hears that it left.</li>
 * <li>The drop goes to the window at its position, whose answer ends the
 *     drag; without a window, or without an answer in time, nobody took
 *     it.</li>
 * <li>Every window that heard of the start hears the end, once, with where
 *     the drag was last.</li>
 * </ul>
 *
 * Positions are in pixels from the task window's corner. Plain Java, so the
 * host tests run it. Not thread safe: {@link DragDrop} locks.
 *
 * @param <W> a window
 */
final class DragTargets<W> {
    /** A shown window. */
    static final class Window<W> {
        final W id;
        final int left;
        final int top;
        final int right;
        final int bottom;
        /** Takes no touches (FLAG_NOT_TOUCHABLE): nor drags. */
        final boolean untouchable;
        /** Takes the touches outside its frame too (no FLAG_NOT_TOUCH_MODAL). */
        final boolean modal;

        Window(W id, int left, int top, int right, int bottom, boolean untouchable,
                boolean modal) {
            this.id = id;
            this.left = left;
            this.top = top;
            this.right = right;
            this.bottom = bottom;
            this.untouchable = untouchable;
            this.modal = modal;
        }

        private boolean takes(int x, int y) {
            return !untouchable
                    && (modal || (x >= left && x < right && y >= top && y < bottom));
        }
    }

    /** What the windows, and sysd, are told. */
    interface Out<W> {
        void started(W w, float x, float y);

        void location(W w, float x, float y);

        void exited(W w);

        void dropped(W w, float x, float y);

        void ended(W w, float x, float y, boolean result);

        /** A view takes the drop where the drag is now, or none does. */
        void accepting(boolean on);
    }

    private final Out<W> mOut;
    private final Predicate<W> mHears;
    /** The windows that heard of the start, where they were last. */
    private final List<Window<W>> mNotified = new ArrayList<>();
    /** Where the drag was last. */
    private int mX;
    private int mY;
    /** The window the drag is over. */
    private W mTarget;
    /** The window that has a view that takes the drop. */
    private W mAccepting;
    /** The window whose answer to the drop is awaited. */
    private W mDropped;
    private boolean mEnded;

    /** A drag every window may hear of. */
    DragTargets(Out<W> out) {
        this(out, w -> true);
    }

    DragTargets(Out<W> out, Predicate<W> hears) {
        mOut = out;
        mHears = hears;
    }

    private int notified(W id) {
        for (int i = 0; i < mNotified.size(); i++) {
            if (mNotified.get(i).id.equals(id)) {
                return i;
            }
        }
        return -1;
    }

    /**
     * The window at the position; null also when it did not hear of the
     * start: it is in the way of those below it.
     */
    private Window<W> find(List<Window<W>> shown, int x, int y) {
        for (Window<W> w : shown) {
            if (w.takes(x, y)) {
                return notified(w.id) >= 0 ? w : null;
            }
        }
        return null;
    }

    private void start(List<Window<W>> shown, int x, int y) {
        mX = x;
        mY = y;
        // Bottom to top, as DragState's broadcast.
        for (int i = shown.size() - 1; i >= 0; i--) {
            Window<W> w = shown.get(i);
            int known = notified(w.id);
            if (known >= 0) {
                mNotified.set(known, w);
            } else if (mHears.test(w.id)) {
                mNotified.add(w);
                mOut.started(w.id, x - w.left, y - w.top);
            }
        }
    }

    /** The drag starts at {@code x}, {@code y}; it did not move yet. */
    void begin(List<Window<W>> shown, int x, int y) {
        if (!mEnded && mNotified.isEmpty()) {
            start(shown, x, y);
        }
    }

    private void target(W w) {
        if (mTarget != null && !mTarget.equals(w)) {
            mOut.exited(mTarget);
            stopAccepting();
        }
        mTarget = w;
    }

    private void stopAccepting() {
        if (mAccepting != null) {
            mAccepting = null;
            mOut.accepting(false);
        }
    }

    /** The drag is at {@code x}, {@code y} over {@code shown} (top first). */
    void at(List<Window<W>> shown, int x, int y) {
        if (mEnded || mDropped != null) {
            return;
        }
        start(shown, x, y);
        Window<W> w = find(shown, x, y);
        target(w != null ? w.id : null);
        if (w != null) {
            mOut.location(w.id, x - w.left, y - w.top);
        }
    }

    /** The drag left the task window; it may come back. */
    void leave() {
        if (!mEnded && mDropped == null) {
            target(null);
        }
    }

    /**
     * The drop. Returns whether a window got it, which then has to answer
     * ({@link #result}); else the drag has ended.
     */
    boolean drop(List<Window<W>> shown, int x, int y) {
        if (mEnded || mDropped != null) {
            return mDropped != null;
        }
        start(shown, x, y);
        Window<W> w = find(shown, x, y);
        target(w != null ? w.id : null);
        if (w == null) {
            end(false);
            return false;
        }
        mDropped = w.id;
        mOut.dropped(w.id, x - w.left, y - w.top);
        return true;
    }

    /**
     * {@code w} says whether it used the drop; false when the drop did not
     * go to it (an answer after the end is late, not wrong).
     */
    boolean result(W w, boolean consumed) {
        if (mEnded) {
            return notified(w) >= 0;
        }
        if (!w.equals(mDropped)) {
            return false;
        }
        end(consumed);
        return true;
    }

    /** A view of {@code w} takes the drop, or no longer does. */
    void recipient(W w, boolean entered) {
        if (mEnded || mDropped != null) {
            return;
        }
        if (!entered) {
            if (w.equals(mAccepting)) {
                stopAccepting();
            }
        } else if (w.equals(mTarget) && !w.equals(mAccepting)) {
            mAccepting = w;
            mOut.accepting(true);
        }
    }

    /** The drag is over; {@code result}: the drop was used. */
    void end(boolean result) {
        if (mEnded) {
            return;
        }
        mEnded = true;
        for (Window<W> w : mNotified) {
            mOut.ended(w.id, mX - w.left, mY - w.top, result);
        }
    }

    /** Whether a window has the drop and did not answer yet. */
    boolean awaitsResult() {
        return !mEnded && mDropped != null;
    }

    boolean ended() {
        return mEnded;
    }
}
