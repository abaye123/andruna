package org.andruna.server;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Host test of {@link OrderedCalls}: the interleavings in which an app heard
 * of the stop of a service before its start. Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class OrderedCallsTest {
    private static int sFailures;

    private static void same(String what, Object got, Object want) {
        if (!want.equals(got)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + " (want " + want + ")");
        }
    }

    private static void await(CountDownLatch latch) {
        try {
            if (!latch.await(30, TimeUnit.SECONDS)) {
                throw new IllegalStateException("a step did not come");
            }
        } catch (InterruptedException e) {
            throw new IllegalStateException(e);
        }
    }

    private static void on(String name, Runnable r) throws InterruptedException {
        Thread t = new Thread(r, name);
        t.start();
        t.join(30_000);
        same(name + " ended", t.isAlive(), false);
    }

    public static void main(String[] args) throws Exception {
        betweenLockAndCalls();
        betweenTwoCalls();
        failures();
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("OrderedCallsTest ok");
    }

    /** The other thread stops the service before the first one sent anything. */
    private static void betweenLockAndCalls() throws InterruptedException {
        List<String> app = Collections.synchronizedList(new ArrayList<>());
        OrderedCalls<String> calls = new OrderedCalls<>(app::add);
        calls.add("create");
        calls.add("args");
        on("the states", () -> {
            calls.add("stop");
            calls.send();
        });
        calls.send();
        same("before the first call", app, List.of("create", "args", "stop"));
    }

    /** The other thread stops the service while the creation is sent. */
    private static void betweenTwoCalls() throws InterruptedException {
        List<String> app = Collections.synchronizedList(new ArrayList<>());
        CountDownLatch creating = new CountDownLatch(1);
        CountDownLatch stopped = new CountDownLatch(1);
        OrderedCalls<String> calls = new OrderedCalls<>(c -> {
            if (c.equals("create")) {
                creating.countDown();
                await(stopped);
            }
            app.add(c);
        });
        calls.add("create");
        calls.add("args");
        Thread first = new Thread(calls::send, "attach");
        first.start();
        await(creating);
        on("the states", () -> {
            calls.add("stop");
            // Does not wait for the thread that sends.
            calls.send();
        });
        stopped.countDown();
        first.join(30_000);
        same("between two calls", app, List.of("create", "args", "stop"));
    }

    /** A call that fails, and one that is made from a call. */
    private static void failures() {
        List<String> app = new ArrayList<>();
        List<OrderedCalls<String>> self = new ArrayList<>();
        OrderedCalls<String> calls = new OrderedCalls<>(c -> {
            if (c.equals("bad")) {
                throw new IllegalStateException("bad");
            }
            app.add(c);
            if (c.equals("one")) {
                self.get(0).add("inner");
                self.get(0).send();
            }
        });
        self.add(calls);
        calls.add("one");
        calls.add("bad");
        calls.add("two");
        String thrown = "nothing";
        try {
            calls.send();
        } catch (IllegalStateException e) {
            thrown = e.getMessage();
        }
        same("told", thrown, "bad");
        same("the others go on", app, List.of("one", "two", "inner"));
        calls.add("three");
        calls.send();
        same("later ones too", app, List.of("one", "two", "inner", "three"));
    }
}
