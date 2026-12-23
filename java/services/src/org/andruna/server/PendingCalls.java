package org.andruna.server;

import java.io.IOException;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;

/**
 * The calls of the broker channel that wait for sysd's reply, by sequence
 * number. Each reply has exactly one owner: the caller gets it, or, when the
 * caller gave up, {@link #offer} says so and the reader has to close the
 * handle it may carry ({@link #handleIn}). Plain Java, tested on the host.
 */
final class PendingCalls {
    private final Map<Long, CompletableFuture<BrokerCodec.Message>> mWaiting = new HashMap<>();
    private long mNextSeq = 1;
    private boolean mClosed;

    /** The sequence number of a new call. */
    synchronized long add() throws IOException {
        if (mClosed) {
            throw new IOException("the broker channel is closed");
        }
        long seq = mNextSeq++;
        if (mNextSeq > 0xFFFFFFFFL) {
            mNextSeq = 1;
        }
        mWaiting.put(seq, new CompletableFuture<>());
        return seq;
    }

    private synchronized CompletableFuture<BrokerCodec.Message> get(long seq) {
        return mWaiting.get(seq);
    }

    /** The call was not sent, or has ended. */
    synchronized void remove(long seq) {
        mWaiting.remove(seq);
    }

    /** Waits for the reply of {@code seq}; {@code timeoutMs} 0: no limit. */
    BrokerCodec.Message await(long seq, long timeoutMs) throws IOException {
        CompletableFuture<BrokerCodec.Message> f = get(seq);
        try {
            try {
                return timeoutMs == 0 ? f.get() : f.get(timeoutMs, TimeUnit.MILLISECONDS);
            } catch (TimeoutException | InterruptedException e) {
                // Either the reply is refused from here on, or it came just
                // now and is this caller's.
                if (f.cancel(false)) {
                    throw new IOException(e instanceof TimeoutException
                            ? "sysd did not answer in " + timeoutMs + " ms" : "interrupted");
                }
                return f.get();
            }
        } catch (ExecutionException | InterruptedException e) {
            throw new IOException("the broker channel closed");
        } finally {
            remove(seq);
        }
    }

    /** Hands {@code reply} to its caller; false when none waits for it. */
    boolean offer(BrokerCodec.Message reply) {
        CompletableFuture<BrokerCodec.Message> f = get(reply.seq);
        return f != null && f.complete(reply);
    }

    /** Ends every wait; no call can be added after it. */
    synchronized void close() {
        mClosed = true;
        for (CompletableFuture<BrokerCodec.Message> f : mWaiting.values()) {
            f.completeExceptionally(new IOException("closed"));
        }
    }

    /**
     * The handle sysd duplicated into this process with {@code reply}, or 0.
     * A sensor connection's (SENSOR_REPLY) cannot be told without its call.
     */
    static long handleIn(BrokerCodec.Message reply) {
        if (reply.kind == BrokerCodec.HANDLE) {
            return reply.handle;
        }
        if (reply.kind == BrokerCodec.SPEECH_REPLY) {
            try {
                return SpeechWire.decodeResponse(reply.data).handle;
            } catch (SpeechWire.DecodeException e) {
                return 0;
            }
        }
        return 0;
    }
}
