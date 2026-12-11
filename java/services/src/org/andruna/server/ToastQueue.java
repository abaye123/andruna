package org.andruna.server;

import java.util.ArrayDeque;
import java.util.Deque;
import java.util.Iterator;

/**
 * The toasts waiting and the one showing, as NotificationManagerService
 * keeps them: one toast shows at a time, the others wait in order, and a
 * package has at most {@link #MAX_PACKAGE_TOASTS}. Text toasts (shown by
 * sysd) and custom-view toasts (windows of the app) share the queue. Plain
 * Java, so the host test runs it.
 */
final class ToastQueue {
    /** Android's MAX_PACKAGE_TOASTS. */
    static final int MAX_PACKAGE_TOASTS = 5;

    /** One toast; its methods are called with the queue locked. */
    abstract static class Toast {
        final String packageName;
        /** The app's Toast object, by its binder. */
        final Object token;
        long durationMs;

        Toast(String packageName, Object token, long durationMs) {
            this.packageName = packageName;
            this.token = token;
            this.durationMs = durationMs;
        }

        /** Shows it; false when it cannot be shown (its process ended). */
        abstract boolean show();

        /** Takes it away; {@code early} before its time. */
        abstract void hide(boolean early);
    }

    /** Runs a task later. */
    interface Clock {
        void after(long ms, Runnable task);
    }

    private final Clock mClock;
    /** The first one is showing. */
    private final Deque<Toast> mToasts = new ArrayDeque<>();

    ToastQueue(Clock clock) {
        mClock = clock;
    }

    /**
     * Queues {@code t}; false when its package has too many. A toast that
     * is queued already keeps its place and takes the new duration.
     */
    synchronized boolean enqueue(Toast t) {
        int same = 0;
        for (Toast q : mToasts) {
            if (q.packageName.equals(t.packageName)) {
                if (q.token.equals(t.token)) {
                    q.durationMs = t.durationMs;
                    return true;
                }
                same++;
            }
        }
        if (same >= MAX_PACKAGE_TOASTS) {
            return false;
        }
        mToasts.add(t);
        if (mToasts.peek() == t) {
            showFirst();
        }
        return true;
    }

    private void showFirst() {
        while (!mToasts.isEmpty()) {
            Toast t = mToasts.peek();
            if (t.show()) {
                mClock.after(t.durationMs, () -> ended(t));
                return;
            }
            mToasts.remove();
        }
    }

    private synchronized void ended(Toast t) {
        // Cancelled meanwhile: another one shows.
        if (mToasts.peek() == t) {
            mToasts.remove();
            t.hide(false);
            showFirst();
        }
    }

    /** The app cancelled the toast {@code token}. */
    synchronized void cancel(String packageName, Object token) {
        remove(packageName, token);
    }

    /** The package's toasts go: its data was cleared, or it was uninstalled. */
    synchronized void forget(String packageName) {
        remove(packageName, null);
    }

    private void remove(String packageName, Object token) {
        Toast showing = mToasts.peek();
        boolean next = false;
        for (Iterator<Toast> i = mToasts.iterator(); i.hasNext();) {
            Toast t = i.next();
            if (!t.packageName.equals(packageName) || (token != null && !t.token.equals(token))) {
                continue;
            }
            i.remove();
            if (t == showing) {
                t.hide(true);
                next = true;
            }
        }
        if (next) {
            showFirst();
        }
    }
}
