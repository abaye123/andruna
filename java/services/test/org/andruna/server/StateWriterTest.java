package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.io.PrintStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

/** Host test of {@link StateWriter} and {@link StateFile}, on real files. */
public final class StateWriterTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static byte[] text(String s) {
        return s.getBytes(StandardCharsets.UTF_8);
    }

    private static String on(File f) throws IOException {
        return Files.readString(f.toPath());
    }

    /** Waits until the files themselves have what was written. */
    private static boolean settled(StateWriter w) {
        return w.flushFiles(30_000);
    }

    private static String read(File f) {
        byte[] b = new StateFile(f, new StateWriter("test-reader")).read();
        return b != null ? new String(b, StandardCharsets.UTF_8) : null;
    }

    /** The files in {@code dir} whose names begin with {@code name}. */
    private static List<String> beside(File dir, String name) {
        String[] all = dir.list((d, n) -> n.startsWith(name));
        java.util.Arrays.sort(all);
        return List.of(all);
    }

    /** Holds the writer, as a disk that does not answer. */
    private static CountDownLatch stall(StateWriter w) throws InterruptedException {
        CountDownLatch go = new CountDownLatch(1);
        CountDownLatch in = new CountDownLatch(1);
        w.after(() -> {
            in.countDown();
            try {
                go.await();
            } catch (InterruptedException e) {
                throw new IllegalStateException(e);
            }
        });
        in.await();
        return go;
    }

    private static void newestWins(File dir) throws Exception {
        StateWriter w = new StateWriter("test-newest");
        File file = new File(dir, "system/newest.txt");
        File other = new File(dir, "system/other.txt");
        StateFile a = new StateFile(file, w);
        StateFile b = new StateFile(other, w);
        check(a.read() == null && a.readLines() == null, "nothing kept yet");
        CountDownLatch go = stall(w);
        AtomicInteger asked = new AtomicInteger();
        long t = System.nanoTime();
        for (int i = 0; i < 1000; i++) {
            String s = "state " + i;
            a.write(() -> {
                asked.incrementAndGet();
                return text(s);
            });
        }
        b.write(() -> text("b"));
        check(System.nanoTime() - t < 1_000_000_000L, "a change does not wait for the disk");
        check(!w.flush(50), "a flush gives up in its time");
        check(!file.exists(), "nothing written while the disk is busy");
        go.countDown();
        check(settled(w), "flushed");
        check(on(file).equals("state 999") && on(other).equals("b"), "the newest state");
        check(asked.get() == 1, "one write for all changes: " + asked);
        check(!new File(file.getPath() + ".new").exists(), "no temporary file left");

        // The same content again leaves the file alone.
        check(file.setLastModified(1_000_000_000_000L), "set the time");
        a.write(() -> text("state 999"));
        check(settled(w) && file.lastModified() == 1_000_000_000_000L, "not written again");
        a.write(() -> text("over it"));
        a.sync();
        check(read(file).equals("over it"), "kept after sync");
        check(settled(w) && on(file).equals("over it"), "and in the file's place");
        check(new String(new StateFile(file, w).read(), StandardCharsets.UTF_8)
                .equals("over it"), "read back");
        Files.move(file.toPath(), new File(file.getPath() + ".new").toPath());
        check(new StateFile(file, w).read() != null && new StateFile(file, w).readLines() == null,
                "a new file alone is for readers that see a cut one");
    }

    private static void failures(File dir) throws Exception {
        StateWriter w = new StateWriter("test-failures");
        // A file where the directory has to be.
        File blocked = new File(dir, "blocked");
        Files.writeString(blocked.toPath(), "x");
        StateFile f = new StateFile(new File(blocked, "state.txt"), w);
        List<String> kept = Collections.synchronizedList(new ArrayList<>());
        PrintStream err = System.err;
        ByteArrayOutputStream said = new ByteArrayOutputStream();
        System.setErr(new PrintStream(said, true, StandardCharsets.UTF_8));
        try {
            for (int i = 0; i < 3; i++) {
                f.write(() -> text("lost"));
                check(!w.flush(10_000), "a failed write is not flushed");
            }
            boolean threw = false;
            try {
                f.sync();
            } catch (IOException e) {
                threw = true;
            }
            check(threw, "sync tells of the failure");
            w.whenKept(() -> kept.add("reset"));
            StateFile good = new StateFile(new File(dir, "good.txt"), w);
            good.write(() -> text("good"));
            check(!w.flush(10_000) && w.settler().await(10_000) && on(new File(dir, "good.txt")).equals("good"),
                    "other files are written");
            check(kept.isEmpty(), "not kept while a file is missing");
        } finally {
            System.setErr(err);
        }
        String out = said.toString(StandardCharsets.UTF_8);
        check(out.split("cannot write", -1).length == 2, "told once: " + out);
        Files.delete(blocked.toPath());
        // By itself after a while, without another change.
        long end = System.nanoTime() + 60_000_000_000L;
        while (kept.isEmpty() && System.nanoTime() < end) {
            Thread.sleep(20);
        }
        check(read(new File(blocked, "state.txt")).equals("lost"), "tried again by itself");
        f.write(() -> text("found"));
        f.sync();
        check(w.flush(10_000), "written at the next change");
        check(kept.equals(List.of("reset")), "kept once everything is on disk: " + kept);
        // One that failed for a moment is written by the end's flush.
        AtomicInteger n = new AtomicInteger();
        said.reset();
        System.setErr(new PrintStream(said, true, StandardCharsets.UTF_8));
        try {
            f.write(() -> {
                if (n.getAndIncrement() == 0) {
                    throw new IOException("busy");
                }
                return text("second try");
            });
            CountDownLatch done = new CountDownLatch(1);
            w.after(done::countDown);
            done.await();
            check(w.flush(10_000), "tried again by the flush: "
                    + said.toString(StandardCharsets.UTF_8));
        } finally {
            System.setErr(err);
        }
        check(read(new File(blocked, "state.txt")).equals("second try"), "by the flush");
    }

    /**
     * The file cannot be replaced (a directory with a file is in its place):
     * the end does not wait for it, the next system server reads the last
     * change, and finishes the replacement when it can.
     */
    private static void heldReplacement(File dir) throws Exception {
        File file = new File(dir, "held.txt");
        File in = new File(file, "x");
        file.mkdirs();
        Files.writeString(in.toPath(), "x");
        StateWriter old = new StateWriter("test-old");
        StateFile a = new StateFile(file, old);
        PrintStream err = System.err;
        ByteArrayOutputStream said = new ByteArrayOutputStream();
        System.setErr(new PrintStream(said, true, StandardCharsets.UTF_8));
        StateWriter next = new StateWriter("test-next");
        StateFile b = new StateFile(file, next);
        try {
            a.write(() -> text("state of gone"));
            List<String> kept = Collections.synchronizedList(new ArrayList<>());
            check(old.flush(10_000), "kept without the replacement");
            a.write(() -> text("state without it"));
            old.whenKept(() -> kept.add("reset"));
            check(old.flush(10_000) && !old.settler().await(200), "the end waits for no replacement");
            check(kept.equals(List.of("reset")), "a reset is kept");

            check(new String(b.read(), StandardCharsets.UTF_8).equals("state without it"),
                    "the next server has the last change");
            check(b.readLines()[0].equals("state without it"), "also by lines");
            b.write(() -> text("newer"));
            check(next.flush(10_000) && read(file).equals("newer"), "and changes it");
        } finally {
            System.setErr(err);
        }
        Files.delete(in.toPath());
        Files.delete(file.toPath());
        check(settled(old) && settled(next), "replaced once it can be");
        check(on(file).equals("newer"), "by the newest state");
        check(beside(dir, "held.txt").equals(List.of("held.txt")), "nothing left beside it: "
                + beside(dir, "held.txt"));
        String out = said.toString(StandardCharsets.UTF_8);
        check(out.split("cannot replace", -1).length <= 4, "told once for each: " + out);
    }

    /** What earlier runs and versions can have left. */
    private static void leftBehind(File dir) throws Exception {
        File file = new File(dir, "left.txt");
        Files.writeString(file.toPath(), "file");
        Files.writeString(new File(dir, "left.txt.new").toPath(), "cu");
        Files.writeString(new File(dir, "left.txt.next.x").toPath(), "no number");
        check(read(file).equals("file"), "a cut new file is not read");
        Files.writeString(new File(dir, "left.txt.next.9").toPath(), "nine");
        Files.writeString(new File(dir, "left.txt.next.10").toPath(), "ten");
        StateWriter w = new StateWriter("test-left");
        // The next write comes before anything was replaced.
        StateFile f = new StateFile(file, w);
        f.write(() -> text("eleven"));
        check(settled(w) && on(file).equals("eleven"), "the next write is the newest");
        check(beside(dir, "left.txt").equals(List.of("left.txt", "left.txt.next.x")),
                "the others are gone: " + beside(dir, "left.txt"));
        Files.writeString(new File(dir, "left.txt.next.3").toPath(), "three");
        check(new String(f.read(), StandardCharsets.UTF_8).equals("three"), "taken by a read");
        check(settled(w) && on(file).equals("three"), "which finishes the replacement");
    }

    /** A service's lock is held while its state changes, and taken by its content. */
    private static void locks(File dir) throws Exception {
        StateWriter w = new StateWriter("test-locks");
        StateFile f = new StateFile(new File(dir, "locks.txt"), w);
        Object lock = new Object();
        int[] state = {0};
        Thread[] threads = new Thread[4];
        for (int i = 0; i < threads.length; i++) {
            threads[i] = new Thread(() -> {
                for (int k = 0; k < 500; k++) {
                    synchronized (lock) {
                        state[0]++;
                        f.write(() -> {
                            synchronized (lock) {
                                return text("" + state[0]);
                            }
                        });
                    }
                }
            });
            threads[i].start();
        }
        for (Thread t : threads) {
            t.join();
        }
        CountDownLatch kept = new CountDownLatch(1);
        w.whenKept(kept::countDown);
        check(kept.await(30, TimeUnit.SECONDS), "kept");
        check(read(new File(dir, "locks.txt")).equals("2000"), "the last of all changes");
        new StateFile(null, w).write(() -> {
            throw new IllegalStateException("a null file keeps nothing");
        });
        new StateFile(null, w).sync();
    }

    public static void main(String[] args) throws Exception {
        File dir = new File(args[0]);
        dir.mkdirs();
        newestWins(dir);
        failures(dir);
        heldReplacement(dir);
        leftBehind(dir);
        locks(dir);
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("StateWriterTest: ok");
    }
}
