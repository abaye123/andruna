package org.andruna.server;

import java.io.File;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Host test of {@link InstallSessions}: ownership and order of a session's
 * calls, children, and what stays across a start of the system server. Run
 * by {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class InstallSessionsTest {
    private static int sFailures;
    private static long sNow = 1_795_000_000_000L;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static void eq(Object got, Object want, String what) {
        check(want.equals(got), what + ": " + got + ", want " + want);
    }

    private static void refused(Class<? extends RuntimeException> with, Runnable r, String what) {
        try {
            r.run();
            check(false, what + " is refused");
        } catch (RuntimeException e) {
            check(with.isInstance(e), what + ": " + e);
        }
    }

    private static InstallSessions.Params params(boolean multi) {
        InstallSessions.Params p = new InstallSessions.Params();
        p.mode = 1;
        p.multiPackage = multi;
        return p;
    }

    private static List<Integer> ids(List<InstallSessions.Entry> all) {
        List<Integer> out = new ArrayList<>();
        for (InstallSessions.Entry e : all) {
            out.add(e.id);
        }
        return out;
    }

    private static InstallSessions open(File f) {
        return new InstallSessions(f, () -> sNow);
    }

    public static void main(String[] args) throws Exception {
        File dir = new File(args[0]);
        dir.mkdirs();
        one();
        several();
        concurrent();
        kept(new File(dir, "kept.bin"));
        damaged(new File(dir, "damaged.bin"));
        expired(new File(dir, "expired.bin"));
        System.out.println(sFailures == 0 ? "install sessions: all passed"
                : "install sessions: " + sFailures + " failures");
        System.exit(sFailures == 0 ? 0 : 1);
    }

    private static void one() {
        InstallSessions s = open(null);
        InstallSessions.Entry e = s.create(5, "org.a", 10001, params(false));
        refused(IllegalStateException.class, () -> s.create(5, "org.a", 10001, params(false)),
                "an id twice");
        eq(ids(s.parts(e)), List.of(5), "a session installs its own files");
        s.wrote(e, "base.apk");
        refused(IllegalStateException.class, () -> s.removeSplit(e, "a"),
                "removeSplit without a package name");
        e.params.appPackageName = "org.t";
        refused(IllegalArgumentException.class, () -> s.removeSplit(e, "../a"), "a path");
        s.removeSplit(e, "config.de");
        eq(s.confirming(5, 10001) == null, true, "nothing to confirm before the commit");
        Object first = new Object();
        eq(s.commit(e, first), true, "the commit");
        eq(s.commit(e, new Object()), false, "a second commit");
        check(e.receiver == first, "the first receiver gets the result");
        refused(SecurityException.class, () -> s.checkOpen(e, "openWrite"), "a late write");
        refused(SecurityException.class, () -> s.removeSplit(e, "b"), "a late removeSplit");
        eq(s.confirming(5, 10002) == null, true, "another app's confirmation");
        check(s.confirming(5, 10001) == e, "the confirmation");
        eq(s.confirming(5, 10001) == null, true, "the confirmation started twice");
        eq(ids(s.abandon(e)), List.of(), "not abandoned while the user is asked");
        check(s.get(5) == e, "it is there until the answer");
        eq(ids(s.end(e)), List.of(5), "the end");
        InstallSessions.Entry given = s.create(6, "org.a", 10001, params(false));
        s.commit(given, first);
        eq(ids(s.abandon(given)), List.of(6), "abandoned before the question");
        eq(ids(s.abandon(given)), List.of(), "abandoned again");
        eq(s.confirming(6, 10001) == null, true, "nothing to confirm then");
        InstallSessions.Entry many = s.create(7, "org.a", 10001, params(false));
        many.params.appPackageName = "org.x";
        for (int i = 0; i < InstallSessions.MAX_REMOVED; i++) {
            s.removeSplit(many, "s" + i);
        }
        s.removeSplit(many, "s0");
        refused(IllegalStateException.class, () -> s.removeSplit(many, "more"),
                "one more split to remove");
        s.end(many);
        eq(ids(s.end(e)), List.of(), "the end again");
        refused(SecurityException.class, () -> s.commit(e, first), "a commit after the end");
        // The most one app has; another one is not in its way.
        for (int i = 1; i <= InstallSessions.MAX_SESSIONS; i++) {
            s.create(100 + i, "org.a", 10001, params(false));
        }
        refused(IllegalStateException.class, () -> s.create(200, "org.a", 10001, params(false)),
                "one more session");
        s.create(200, "org.b", 10002, params(false));
        eq(s.forget("org.a").size(), InstallSessions.MAX_SESSIONS, "an app that is gone");
        eq(ids(s.all()), List.of(200), "the other app's stay");
    }

    private static void several() {
        InstallSessions s = open(null);
        InstallSessions.Entry p = s.create(1, "org.a", 10001, params(true));
        InstallSessions.Entry a = s.create(3, "org.a", 10001, params(false));
        InstallSessions.Entry b = s.create(2, "org.a", 10001, params(false));
        InstallSessions.Entry other = s.create(9, "org.b", 10002, params(false));
        InstallSessions.Entry q = s.create(4, "org.a", 10001, params(true));
        eq(ids(s.parts(p)), List.of(), "no children yet");
        refused(IllegalStateException.class, () -> s.addChild(a, 2), "a child of a single one");
        refused(IllegalStateException.class, () -> s.addChild(p, 77), "an unknown child");
        refused(IllegalStateException.class, () -> s.addChild(p, 9), "another app's session");
        refused(IllegalStateException.class, () -> s.addChild(p, 4), "a multi child");
        eq(other.parent, InstallSessions.INVALID_ID, "the other app's session is not touched");
        s.addChild(p, 3);
        s.addChild(p, 3);
        s.addChild(p, 2);
        eq(ids(s.parts(p)), List.of(2, 3), "the children");
        refused(IllegalStateException.class, () -> s.addChild(q, 3), "a second parent");
        s.removeChild(p, 2);
        s.removeChild(p, 2);
        eq(b.parent, InstallSessions.INVALID_ID, "no longer a child");
        s.addChild(p, 2);
        refused(IllegalStateException.class, () -> s.commit(a, "r"), "the commit of a child");
        refused(IllegalStateException.class, () -> s.seal(a), "the seal of a child");
        refused(IllegalStateException.class, () -> s.abandon(a), "the abandon of a child");
        eq(s.commit(p, "r"), true, "the commit");
        refused(SecurityException.class, () -> s.checkOpen(a, "openWrite"),
                "a write to a child after it");
        refused(SecurityException.class, () -> s.removeChild(p, 2), "a child taken out after it");
        check(s.confirming(3, 10001) == null && s.confirming(1, 10001) == p,
                "the parent is confirmed");
        eq(ids(s.end(p)), List.of(1, 2, 3), "they end together");
        eq(ids(s.all()), List.of(4, 9), "the others stay");
    }

    /** Many commits and confirmations at once: one of each goes on. */
    private static void concurrent() throws Exception {
        InstallSessions s = open(null);
        for (int round = 0; round < 50; round++) {
            InstallSessions.Entry e = s.create(1 + round, "org.a", 10001, params(false));
            AtomicInteger commits = new AtomicInteger();
            AtomicInteger asks = new AtomicInteger();
            AtomicInteger ends = new AtomicInteger();
            CountDownLatch go = new CountDownLatch(1);
            List<Thread> all = new ArrayList<>();
            for (int i = 0; i < 4; i++) {
                Thread t = new Thread(() -> {
                    try {
                        go.await();
                    } catch (InterruptedException x) {
                        return;
                    }
                    try {
                        if (s.commit(e, new Object())) {
                            commits.incrementAndGet();
                        }
                    } catch (SecurityException x) {
                        // It ended already.
                    }
                    if (s.confirming(e.id, 10001) != null) {
                        asks.incrementAndGet();
                        ends.addAndGet(s.end(e).size());
                    }
                });
                t.start();
                all.add(t);
            }
            go.countDown();
            for (Thread t : all) {
                t.join();
            }
            check(commits.get() == 1 && asks.get() == 1 && ends.get() == 1,
                    "once each: " + commits + " " + asks + " " + ends);
        }
    }

    private static void kept(File f) throws Exception {
        InstallSessions s = open(f);
        eq(s.load(), List.of(), "nothing kept");
        InstallSessions.Params p = params(false);
        p.mode = 2;
        p.installFlags = 0x1000;
        p.sizeBytes = 1L << 33;
        p.appPackageName = "org.t";
        p.appLabel = "\u05e9\u05dc\u05d5\u05dd".repeat(30_000);
        p.appIcon = new byte[] {1, 2, 3};
        p.originatingUri = "https://example.org/";
        p.originatingUid = -1;
        p.enabledSettingPersistent = true;
        InstallSessions.Entry e = s.create(7, "org.a", 10001, p);
        s.wrote(e, "base.apk");
        s.wrote(e, "b.apk");
        s.removeSplit(e, "config.de");
        InstallSessions.Entry done = s.create(8, "org.b", 10002, params(false));
        s.commit(done, "receiver");
        InstallSessions.Entry parent = s.create(20, "org.b", 10002, params(true));
        s.create(21, "org.b", 10002, params(false));
        s.create(22, "org.b", 10002, params(false));
        s.addChild(parent, 21);
        s.addChild(parent, 22);
        s.end(s.create(30, "org.b", 10002, params(false)));
        s.sync();

        sNow += 1000;
        InstallSessions t = open(f);
        eq(t.load(), List.of(), "nothing is lost");
        eq(ids(t.all()), List.of(7, 8, 20, 21, 22), "the sessions");
        InstallSessions.Entry k = t.get(7);
        check(k.packageName.equals("org.a") && k.uid == 10001 && k.created == e.created
                && k.params.mode == 2 && k.params.installFlags == 0x1000
                && k.params.sizeBytes == 1L << 33 && k.params.appPackageName.equals("org.t")
                && k.params.appLabel.equals(p.appLabel)
                && Arrays.equals(k.params.appIcon, p.appIcon)
                && k.params.originatingUri.equals(p.originatingUri)
                && k.params.originatingUid == -1 && k.params.referrerUri == null
                && k.params.enabledSettingPersistent && !k.sealed, "what was asked for");
        eq(new ArrayList<>(k.names), List.of("base.apk", "b.apk"), "the files");
        eq(new ArrayList<>(k.removed), List.of("config.de"), "the removed splits");
        eq(ids(t.parts(t.get(20))), List.of(21, 22), "the children");
        eq(t.get(21).parent, 20, "the parent");
        // A commit whose receiver is lost waits for another one.
        check(t.get(8).committed && t.confirming(8, 10002) == null, "nobody to tell");
        refused(SecurityException.class, () -> t.checkOpen(t.get(8), "openWrite"),
                "a write after the restart");
        eq(t.commit(t.get(8), "again"), true, "it is committed again");
        eq(t.commit(t.get(8), "more"), false, "once");
        check(t.confirming(8, 10002) != null, "and confirmed");

        // sysd has no files of 22, and nothing is known of 7.
        List<InstallSessions.Entry> asked = t.all();
        InstallSessions.Entry later = t.create(40, "org.a", 10001, params(false));
        eq(ids(t.retain(asked, Set.of(8, 20, 21))), List.of(7, 20, 21, 22),
                "a session goes with those it was one install with");
        eq(ids(t.all()), List.of(8, 40), "the rest, and one made meanwhile");
        eq(ids(t.retain(List.of(later), Set.of())), List.of(40), "asked about");
        t.sync();
        InstallSessions u = open(f);
        u.load();
        eq(ids(u.all()), List.of(8), "kept so");
    }

    private static void damaged(File f) throws Exception {
        InstallSessions s = open(f);
        s.create(1, "org.a", 10001, params(false));
        s.create(2, "org.b", 10002, params(false));
        InstallSessions.Entry p = s.create(3, "org.b", 10002, params(true));
        s.create(4, "org.b", 10002, params(false));
        s.create(5, "org.b", 10002, params(false));
        s.addChild(p, 4);
        s.addChild(p, 5);
        s.create(6, "org.c", 10003, params(false));
        s.sync();
        byte[] good = newest(f);
        // Where each record begins.
        List<Integer> at = new ArrayList<>();
        java.nio.ByteBuffer b = java.nio.ByteBuffer.wrap(good);
        for (int i = 12; i < good.length; i += 8 + b.getInt(i)) {
            at.add(i);
        }
        eq(at.size(), 6, "the records");
        byte[] one = good.clone();
        one[at.get(1) + 20] ^= 1;
        eq(after(f, one), List.of(1, 3, 4, 5, 6), "one damaged record");
        byte[] child = good.clone();
        child[at.get(4) + 20] ^= 1;
        eq(after(f, child), List.of(1, 2, 6), "a damaged child");
        byte[] parent = good.clone();
        parent[at.get(2) + 20] ^= 1;
        eq(after(f, parent), List.of(1, 2, 6), "a damaged parent");
        eq(after(f, Arrays.copyOf(good, at.get(1) + 30)), List.of(1), "a cut file");
        byte[] length = good.clone();
        length[at.get(2)] = 0x7f;
        eq(after(f, length), List.of(1, 2), "a wrong length");
        // A large record is not a wrong one.
        InstallSessions large = open(new File(f.getParentFile(), "large.bin"));
        InstallSessions.Params icon = params(false);
        icon.appIcon = new byte[5 << 20];
        large.create(1, "org.a", 10001, icon);
        large.create(2, "org.b", 10002, params(false));
        large.sync();
        InstallSessions again = open(new File(f.getParentFile(), "large.bin"));
        eq(again.load(), List.of(), "nothing of a large one is lost");
        eq(ids(again.all()), List.of(1, 2), "nor of the ones after it");
        // A file that is there and cannot be read is not an empty one.
        File locked = new File(f.getParentFile(), "locked.bin");
        locked.mkdirs();
        try {
            open(locked).load();
            check(false, "an unreadable file was taken for none");
        } catch (java.io.IOException e) {
            check(e.getMessage().contains("cannot read"), "why: " + e);
        }
        eq(after(f, new byte[0]), List.of(), "an empty file");
        eq(after(f, new byte[4096]), List.of(), "zeros");
        // Any one byte: no exception, and never a session nobody made.
        for (int i = 0; i < good.length; i++) {
            byte[] x = good.clone();
            x[i] ^= 0x55;
            List<Integer> left = after(f, x);
            check(Set.of(1, 2, 3, 4, 5, 6).containsAll(left), "byte " + i + ": " + left);
        }
    }

    /** What the state file's reader takes: the newest state beside it, or the file. */
    private static byte[] newest(File f) throws Exception {
        byte[] b = new StateFile(f).read();
        check(b != null, "the file is there");
        return b;
    }

    /** The sessions after a start on {@code content}, whose loss must be told. */
    private static List<Integer> after(File f, byte[] content) throws Exception {
        File one = new File(f.getParentFile(), "one-" + sNext++ + ".bin");
        Files.write(one.toPath(), content);
        InstallSessions s = new InstallSessions(new StateFile(one), () -> sNow);
        List<String> told = s.load();
        check(!told.isEmpty(), "a loss is told");
        s.sync();
        return ids(s.all());
    }

    private static int sNext;

    private static void expired(File f) throws Exception {
        InstallSessions s = open(f);
        s.create(1, "org.a", 10001, params(false));
        InstallSessions.Entry p = s.create(2, "org.a", 10001, params(true));
        sNow += InstallSessions.MAX_AGE_MS - 1;
        // Children end with their parent, however new they are.
        s.create(3, "org.a", 10001, params(false));
        s.addChild(p, 3);
        s.create(4, "org.a", 10001, params(false));
        s.sync();
        InstallSessions t = open(f);
        t.load();
        eq(ids(t.all()), List.of(1, 2, 3, 4), "just before three days");
        sNow += 1;
        InstallSessions u = open(f);
        eq(u.load().size(), 2, "the expiry is told");
        eq(ids(u.all()), List.of(4), "after three days");
        u.sync();
    }
}
