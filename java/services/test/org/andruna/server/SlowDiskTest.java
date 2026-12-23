package org.andruna.server;

import java.io.ByteArrayInputStream;
import java.io.File;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Host test of the control lines while the disk does not answer: the lines
 * change the stores of the services, the {@link StateWriter}'s thread is
 * held up as by a rename that takes seconds, and the reader goes on, so
 * the launch behind an {@code installer-source} line reaches the process
 * that attaches. The argument is a directory for the files.
 */
public final class SlowDiskTest {
    private static final String APP = "org.example.app";
    private static final String GONE = "org.example.gone";
    private static final int UID = 10_001;
    /** The disk answers never in the test; this is only for a busy PC. */
    private static final long FAST_MS = 5_000;
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    /** The stores the lines change, as the services hold them. */
    private static final class Stores {
        final InstallerSources installers;
        final ComponentStates components;
        final AppLocales locales;
        final ExitRecords exits;
        final UriGrantTable grants;
        final ShortcutStore shortcuts;
        final Map<String, ShortcutStore.Entry> shortcutsOf = new HashMap<>();

        Stores(File dir) {
            installers = new InstallerSources(new File(dir, "installers.txt"));
            components = new ComponentStates(new File(dir, "components.txt"));
            locales = new AppLocales(new File(dir, "locales.txt"));
            exits = new ExitRecords(new File(dir, "exits.txt"), pid -> 100);
            grants = new UriGrantTable(new File(dir, "grants.txt"));
            shortcuts = new ShortcutStore(new File(dir, "shortcuts.bin"));
            shortcutsOf.putAll(shortcuts.load());
        }

        void fill(String pkg) {
            installers.set(pkg, InstallerSources.ON);
            components.set(0, pkg, pkg + ".Main", 2);
            locales.set(pkg, "he");
            UriGrantTable.Address a = new UriGrantTable.Address("content://files/" + pkg,
                    "files", List.of(pkg));
            grants.grant("org.example.owner", 10_009, "org.example.owner", pkg, UID, a,
                    UriGrantTable.READ | UriGrantTable.PERSISTABLE, null, 0);
            grants.persist(UID, a, UriGrantTable.READ, true, 1);
            shortcutsOf.put(pkg, new ShortcutStore.Entry(UID, List.of(new byte[] {1, 2, 3})));
            shortcuts.save(shortcutsOf);
        }

        void forget(String pkg) {
            installers.forgetPackage(pkg);
            components.forgetPackage(pkg);
            locales.forgetPackage(pkg);
            exits.forgetPackage(pkg);
            grants.forget(pkg);
            shortcutsOf.remove(pkg);
            shortcuts.save(shortcutsOf);
        }

        boolean has(String pkg) {
            return installers.choice(pkg) == InstallerSources.ON
                    || components.getPackage(0, pkg) != 0
                    || !components.classes(0, pkg, 2).isEmpty()
                    || !String.valueOf(locales.get(pkg)).replace("null", "").isEmpty()
                    || !grants.persisted(pkg, true).isEmpty()
                    || shortcutsOf.containsKey(pkg);
        }
    }

    public static void main(String[] args) throws Exception {
        File dir = new File(args[0]);
        dir.mkdirs();
        Stores s = new Stores(dir);
        s.fill(GONE);
        check(StateWriter.SYSTEM.flush(30_000), "the first state is on disk");
        check(new Stores(dir).has(GONE), "and read again");

        // The disk stops answering.
        CountDownLatch disk = new CountDownLatch(1);
        CountDownLatch stuck = new CountDownLatch(1);
        StateWriter.SYSTEM.after(() -> {
            stuck.countDown();
            try {
                disk.await();
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        });
        check(stuck.await(30, TimeUnit.SECONDS), "the writer is held up");

        Launches<String> launches = new Launches<>();
        List<String> replies = Collections.synchronizedList(new ArrayList<>());
        String lines = "installer-source " + APP + " default\n"
                + "fill " + APP + "\n"
                + "installer-source " + APP + " on\n"
                + "process-exit " + APP + " " + APP + " 42 1 0 exit -\n"
                + "package-reset " + GONE + " removed\n"
                + "open-link secret\n"
                + "launch 3 " + APP + "\n";
        CompletableFuture<String> attached = CompletableFuture.supplyAsync(
                () -> launches.await(3, UID, FAST_MS));
        Set<String> refused = Collections.synchronizedSet(new java.util.HashSet<>());
        CompletableFuture<Void> reader = CompletableFuture.runAsync(() -> {
            try {
                ControlLines.read(new ByteArrayInputStream(
                        lines.getBytes(StandardCharsets.UTF_8)), line -> {
                    String[] w = line.split(" ");
                    switch (w[0]) {
                        case "installer-source":
                            s.installers.set(w[1], w[2].equals("on") ? InstallerSources.ON
                                    : InstallerSources.FOLLOW_LIST);
                            replies.add(line);
                            return true;
                        case "fill":
                            s.fill(w[1]);
                            return true;
                        case "process-exit":
                            s.exits.exited(ProcessRun.parse(w, 1), 1, 0, w[6], null, UID);
                            return true;
                        case "package-reset":
                            s.forget(w[1]);
                            StateWriter.SYSTEM.whenKept(() -> replies.add("kept " + w[1]));
                            return true;
                        case "launch":
                            launches.add(Long.parseLong(w[1]), UID, w[2]);
                            return true;
                        default:
                            return false;
                    }
                }, refused::add);
            } catch (java.io.IOException e) {
                throw new IllegalStateException(e);
            }
        });
        check(APP.equals(attached.get(30, TimeUnit.SECONDS)), "the launch reached its process");
        reader.get(30, TimeUnit.SECONDS);
        check(refused.equals(Set.of("open-link")), "a refused line's kind only: " + refused);
        check(replies.equals(List.of("installer-source " + APP + " default",
                "installer-source " + APP + " on")), "answered; nothing kept yet: " + replies);
        check(s.has(APP) && !s.has(GONE), "the services know the new state");
        check(new Stores(dir).has(GONE), "the disk has the old one");
        check(!StateWriter.SYSTEM.flush(50), "an end in between gives up after its time");

        disk.countDown();
        check(StateWriter.SYSTEM.flush(30_000), "written once the disk answers");
        Stores again = new Stores(dir);
        check(again.has(APP) && again.installers.choice(APP) == InstallerSources.ON,
                "the newest state");
        check(!again.has(GONE), "the removed package does not come back");
        CountDownLatch done = new CountDownLatch(1);
        StateWriter.SYSTEM.whenKept(done::countDown);
        check(done.await(30, TimeUnit.SECONDS) && replies.contains("kept " + GONE),
                "kept is told after the write");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("SlowDiskTest: ok");
    }
}
