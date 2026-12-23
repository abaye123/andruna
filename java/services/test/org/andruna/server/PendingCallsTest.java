package org.andruna.server;

import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Host test of {@link PendingCalls}: every reply has exactly one owner, also
 * when it arrives as its caller gives up. Run by {@code python
 * java/services/build.py --test}; exits 1 on a failure.
 */
public final class PendingCallsTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static BrokerCodec.Message reply(int kind, long seq) {
        BrokerCodec.Message m = new BrokerCodec.Message();
        m.kind = kind;
        m.seq = seq;
        return m;
    }

    private static String fails(PendingCalls p, long seq, long timeoutMs) {
        try {
            p.await(seq, timeoutMs);
            return "answered";
        } catch (IOException e) {
            return e.getMessage();
        }
    }

    private static void owners() throws Exception {
        PendingCalls p = new PendingCalls();
        long a = p.add();
        long b = p.add();
        check(a != b, "one number for two calls");
        BrokerCodec.Message rb = reply(BrokerCodec.HANDLE, b);
        check(p.offer(rb), "b waits");
        check(!p.offer(reply(BrokerCodec.HANDLE, b)), "a second reply has no owner");
        check(p.await(b, 1000) == rb, "b's reply");
        check(!p.offer(reply(BrokerCodec.HANDLE, b)), "b has ended");
        // The late reply.
        check(fails(p, a, 20).startsWith("sysd did not answer"), "a's time is up");
        check(!p.offer(reply(BrokerCodec.HANDLE, a)), "a's late reply has no owner");
        check(!p.offer(reply(BrokerCodec.HANDLE, 77)), "never called");
        long c = p.add();
        p.remove(c);
        check(!p.offer(reply(BrokerCodec.HANDLE, c)), "c was not sent");
    }

    /** Replies that arrive around the end of the wait: owned once each. */
    private static void race() throws Exception {
        PendingCalls p = new PendingCalls();
        AtomicInteger got = new AtomicInteger();
        int refused = 0;
        int n = 300;
        for (int i = 0; i < n; i++) {
            long seq = p.add();
            Thread t = new Thread(() -> {
                try {
                    p.await(seq, 2);
                    got.incrementAndGet();
                } catch (IOException e) {
                    // Gave up.
                }
            });
            t.start();
            Thread.sleep(2);
            if (!p.offer(reply(BrokerCodec.HANDLE, seq))) {
                refused++;
            }
            t.join();
        }
        check(got.get() + refused == n, got + " taken and " + refused + " refused of " + n);
    }

    private static void close() throws Exception {
        PendingCalls p = new PendingCalls();
        List<Thread> waiting = new ArrayList<>();
        AtomicInteger ended = new AtomicInteger();
        for (int i = 0; i < 3; i++) {
            long seq = p.add();
            // One without a limit.
            long limit = i == 0 ? 0 : 60_000;
            Thread t = new Thread(() -> {
                if (fails(p, seq, limit).equals("the broker channel closed")) {
                    ended.incrementAndGet();
                }
            });
            t.start();
            waiting.add(t);
        }
        p.close();
        for (Thread t : waiting) {
            t.join(20_000);
        }
        check(ended.get() == 3, ended + " of 3 waits ended");
        try {
            p.add();
            check(false, "a call after the end");
        } catch (IOException expected) {
            // Closed.
        }
    }

    private static void handles() {
        BrokerCodec.Message m = reply(BrokerCodec.HANDLE, 1);
        m.handle = 0x1A4;
        check(PendingCalls.handleIn(m) == 0x1A4, "a file's handle");
        m = reply(BrokerCodec.SPEECH_REPLY, 1);
        m.data = new byte[] {(byte) SpeechWire.SPEAKING, 0x34, 0x12, 0, 0, 0, 0, 0, 0};
        check(PendingCalls.handleIn(m) == 0x1234, "a speech pipe's handle");
        m.data = new byte[] {(byte) SpeechWire.BUSY};
        check(PendingCalls.handleIn(m) == 0, "busy has none");
        m.data = new byte[] {(byte) SpeechWire.SPEAKING, 1};
        check(PendingCalls.handleIn(m) == 0, "truncated has none");
        m = reply(BrokerCodec.SENSOR_REPLY, 1);
        m.data = new byte[] {0};
        check(PendingCalls.handleIn(m) == 0, "another reply has none");
    }

    public static void main(String[] args) throws Exception {
        owners();
        race();
        close();
        handles();
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("pending calls: ok");
    }
}
