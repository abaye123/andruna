package org.andruna.server;

import java.util.ArrayDeque;
import java.util.function.Consumer;

/**
 * Calls that are decided under a lock and made outside of it, in the order
 * they were decided. A list of its own per thread does not keep that order:
 * a second thread can decide and make its calls while the first one is
 * between its lock and its calls, and an app would hear that a service
 * stops before it hears that it is created.
 *
 * <p>{@link #add} is called with the owner's lock held, {@link #send}
 * without it. One thread sends at a time; what others add meanwhile it
 * sends too, and their {@link #send} returns at once.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class OrderedCalls<C> {
    private final ArrayDeque<C> mCalls = new ArrayDeque<>();
    private final Consumer<C> mSender;
    private boolean mSending;

    /** {@code sender} makes one call; what it throws ends no other call. */
    OrderedCalls(Consumer<C> sender) {
        mSender = sender;
    }

    synchronized void add(C call) {
        mCalls.add(call);
    }

    /** Makes the calls that wait, unless a thread is at it. */
    void send() {
        synchronized (this) {
            if (mSending) {
                return;
            }
            mSending = true;
        }
        RuntimeException failed = null;
        while (true) {
            C call;
            synchronized (this) {
                call = mCalls.poll();
                if (call == null) {
                    // Together: a call added after this is its adder's to send.
                    mSending = false;
                    break;
                }
            }
            try {
                mSender.accept(call);
            } catch (RuntimeException e) {
                failed = failed == null ? e : failed;
            }
        }
        if (failed != null) {
            throw failed;
        }
    }
}
