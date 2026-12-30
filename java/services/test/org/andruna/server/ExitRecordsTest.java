package org.andruna.server;

import java.io.File;
import java.io.FileOutputStream;
import java.nio.file.Files;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * Host test of {@link ExitRecords}: the binder's death and sysd's report in
 * either order or alone, Android's reason for every cause sysd reports, the
 * reasons of the system server, the limit per package, queries, uninstall
 * and the file. Run by {@code python java/services/build.py --test}; exits 1
 * on a failure.
 */
public final class ExitRecordsTest {
    private static final String PKG = "a.b";
    private static final int UID = 10001;
    private static final long PAIR_MS = 300;
    private static int sFailures;
    /** What the activity manager answers for a pid. */
    private static final Map<Integer, Integer> sImportance = new HashMap<>();

    private static ProcessRun run(String packageName, int pid) {
        return new ProcessRun(new ProcessKey(packageName, packageName), pid);
    }

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static ExitRecords records(File file) {
        return new ExitRecords(file, pid -> sImportance.getOrDefault(pid, 400), PAIR_MS);
    }

    private static List<ExitRecords.Record> all(ExitRecords e) {
        return e.query(UID, PKG, 0, 0);
    }

    /** Waits for {@code n} records of the package. */
    private static List<ExitRecords.Record> await(ExitRecords e, int n) throws Exception {
        long end = System.currentTimeMillis() + 5_000;
        List<ExitRecords.Record> l = all(e);
        while (l.size() < n && System.currentTimeMillis() < end) {
            Thread.sleep(10);
            l = all(e);
        }
        return l;
    }

    private static void is(ExitRecords.Record r, int reason, int sub, int status, String text,
            String what) {
        check(r.reason == reason && r.subReason == sub && r.status == status
                && java.util.Objects.equals(r.description, text), what + ": " + r);
    }

    private static void order() throws Exception {
        // The line, then the death.
        ExitRecords e = records(null);
        sImportance.put(11, 100);
        e.attached(1, PKG, "a.b:main", 11, UID);
        e.exited(run(PKG, 11), 1, 3, "exit", null, UID);
        e.died(1, 11);
        check(all(e).size() == 1, "one record, line first");
        is(all(e).get(0), ExitRecords.REASON_EXIT_SELF, 0, 3, null, "line first");
        check(all(e).get(0).importance == 100 && all(e).get(0).processName.equals("a.b:main")
                && all(e).get(0).pid == 11, "what the process was: " + all(e).get(0));
        // The death, then the line.
        e.attached(2, PKG, PKG, 12, UID);
        e.died(2, 12);
        check(all(e).size() == 1, "waits for sysd's report");
        e.exited(run(PKG, 12), 2, 0, "killed", null, UID);
        check(all(e).size() == 2, "both reports are there");
        is(all(e).get(0), ExitRecords.REASON_SIGNALED, 0, 9, null, "death first");
        // The line alone: a query does not wait for the death.
        e.attached(3, PKG, PKG, 13, UID);
        e.exited(run(PKG, 13), 3, 0, "window-closed", null, UID);
        check(all(e).size() == 3, "a query finishes it");
        e.died(3, 13);
        Thread.sleep(PAIR_MS * 2);
        check(all(e).size() == 3, "its death adds nothing");
        // The death alone: unknown after the wait, and completed by a late line.
        e.attached(4, PKG, PKG, 14, UID);
        e.died(4, 14);
        List<ExitRecords.Record> l = await(e, 4);
        check(l.size() == 4, "the death alone makes a record");
        is(l.get(0), ExitRecords.REASON_UNKNOWN, 0, 0, null, "death alone");
        e.exited(run(PKG, 14), 4, 5, "exit", null, UID);
        check(all(e).size() == 4, "a late line adds no record");
        is(all(e).get(0), ExitRecords.REASON_EXIT_SELF, 0, 5, null, "late line");
        // The same pid again is another process.
        e.attached(5, PKG, PKG, 14, UID);
        e.died(4, 14);
        Thread.sleep(PAIR_MS * 2);
        check(all(e).size() == 4, "an old death does not end the new process");
    }

    private static ExitRecords.Record end(ExitRecords e, long seq, int code, String cause,
            String text) {
        int pid = 1000 + (int) seq;
        e.attached(seq, PKG, PKG, pid, UID);
        e.exited(run(PKG, pid), seq, code, cause, text, UID);
        e.died(seq, pid);
        return all(e).get(0);
    }

    private static void causes() {
        ExitRecords e = records(null);
        is(end(e, 1, 0, "exit", null), ExitRecords.REASON_EXIT_SELF, 0, 0, null, "exit 0");
        is(end(e, 2, 7, "exit", null), ExitRecords.REASON_EXIT_SELF, 0, 7, null, "exit 7");
        is(end(e, 3, 9, "signal", null), ExitRecords.REASON_SIGNALED, 0, 9, null, "signal");
        is(end(e, 4, 0, "killed", null), ExitRecords.REASON_SIGNALED, 0, 9, null, "killed");
        is(end(e, 5, 0, "crash", "java.lang.X: y"), ExitRecords.REASON_CRASH, 0, 0,
                "java.lang.X: y", "crash");
        is(end(e, 6, 11, "crash-native", "guest fault"), ExitRecords.REASON_CRASH_NATIVE, 0, 11,
                "guest fault", "native crash");
        is(end(e, 7, 0, "window-closed", null), ExitRecords.REASON_USER_REQUESTED,
                ExitRecords.SUBREASON_REMOVE_TASK, 0, "remove task", "window closed");
        is(end(e, 8, 0, "data-cleared", null), ExitRecords.REASON_USER_REQUESTED,
                ExitRecords.SUBREASON_FORCE_STOP, 0, "stop a.b due to clear data",
                "data cleared");
        is(end(e, 21, 0, "permission-revoked", null), ExitRecords.REASON_PERMISSION_CHANGE, 0, 0,
                "permissions revoked", "permission revoked");
        is(end(e, 9, 0, "stopped", null), ExitRecords.REASON_USER_REQUESTED,
                ExitRecords.SUBREASON_FORCE_STOP, 0, "stop a.b", "stopped");
        is(end(e, 10, 0, "replaced", null), ExitRecords.REASON_OTHER, 0, 0,
                "replaced by a process with a window", "replaced");
        is(end(e, 11, 0, "shutdown", null), ExitRecords.REASON_OTHER, 0, 0,
                "the system stopped", "shutdown");
        is(end(e, 12, 0, "start-failed", "no"), ExitRecords.REASON_INITIALIZATION_FAILURE, 0, 0,
                "no", "start failed");
        is(end(e, 13, 0, "requested", null), ExitRecords.REASON_OTHER, 0, 0,
                "stopped by the system", "asked for by an earlier system server");
        is(end(e, 14, 0, "new-cause", null), ExitRecords.REASON_UNKNOWN, 0, 0, null,
                "a cause this version does not know");
        // It ended before it attached.
        e.exited(run(PKG, 77), 99, 0, "start-failed", "refused", UID);
        ExitRecords.Record r = all(e).get(0);
        is(r, ExitRecords.REASON_INITIALIZATION_FAILURE, 0, 0, "refused", "never attached");
        check(r.importance == ExitRecords.IMPORTANCE_GONE && r.uid == UID && r.pid == 77
                && r.processName.equals(PKG), "never attached: " + r);
        e.exited(new ProcessRun(new ProcessKey(PKG, "a.b:push"), 78), 100, 0, "start-failed",
                "refused", UID);
        check(all(e).get(0).processName.equals("a.b:push"), "the name of another process");
    }

    private static void systemServer() throws Exception {
        ExitRecords e = records(null);
        // The app reported its crash; its handler then kills the process.
        sImportance.put(21, 100);
        e.attached(1, PKG, PKG, 21, UID);
        e.crashed(21);
        sImportance.put(21, 400);
        e.died(1, 21);
        e.exited(run(PKG, 21), 1, 9, "signal", null, UID);
        is(all(e).get(0), ExitRecords.REASON_CRASH, 0, 0, "crash", "reported crash");
        check(all(e).get(0).importance == 100, "the importance it had when it crashed");
        // The reason given in kill-process wins over sysd's "requested".
        e.attached(2, PKG, PKG, 22, UID);
        sImportance.put(22, 100);
        e.killing(22, ExitRecords.REASON_PACKAGE_STATE_CHANGE, 0, "change a.b");
        sImportance.put(22, 1000);
        e.exited(run(PKG, 22), 2, 0, "requested", null, UID);
        e.died(2, 22);
        is(all(e).get(0), ExitRecords.REASON_PACKAGE_STATE_CHANGE, 0, 0, "change a.b", "kill");
        check(all(e).get(0).importance == 100, "the importance it had when it was killed");
        // It ended by itself, or by the user, before sysd got to it.
        e.attached(3, PKG, PKG, 23, UID);
        e.killing(23, ExitRecords.REASON_OTHER, ExitRecords.SUBREASON_TRIM_EMPTY, "empty");
        e.exited(run(PKG, 23), 3, 0, "window-closed", null, UID);
        is(all(e).get(0), ExitRecords.REASON_USER_REQUESTED, ExitRecords.SUBREASON_REMOVE_TASK,
                0, "remove task", "the window closed first");
        // Without sysd's report the given reason stands.
        e.attached(4, PKG, PKG, 24, UID);
        // Opened again before it was ended: another reason counts then.
        e.killing(24, ExitRecords.REASON_USER_REQUESTED, ExitRecords.SUBREASON_REMOVE_TASK,
                "remove task");
        e.spared(24);
        e.killing(24, ExitRecords.REASON_OTHER, ExitRecords.SUBREASON_TRIM_EMPTY, "empty");
        e.died(4, 24);
        is(await(e, 4).get(0), ExitRecords.REASON_OTHER, ExitRecords.SUBREASON_TRIM_EMPTY, 0,
                "empty", "kill without a report");
    }

    private static void queriesAndLimit() {
        ExitRecords e = records(null);
        for (int i = 1; i <= 20; i++) {
            end(e, i, i, "exit", null);
        }
        e.exited(run("c.d", 5), 100, 0, "exit", null, 10002);
        e.exited(run("a.other", 6), 101, 0, "exit", null, UID);
        List<ExitRecords.Record> l = all(e);
        check(l.size() == ExitRecords.MAX_PER_PACKAGE, "16 kept, not " + l.size());
        check(l.get(0).status == 20 && l.get(15).status == 5, "the newest are kept, first");
        check(e.query(UID, PKG, 0, 3).size() == 3, "maxNum");
        check(e.query(UID, PKG, 1010, 0).size() == 1
                && e.query(UID, PKG, 1010, 0).get(0).status == 10, "by pid");
        check(e.query(UID, null, 0, 0).size() == 17, "every package of the uid");
        check(e.query(10002, PKG, 0, 0).isEmpty(), "another uid's package");
    }

    private static void files(File dir) throws Exception {
        File file = new File(dir, "system/exits.bin");
        ExitRecords e = records(file);
        check(all(e).isEmpty(), "no file yet");
        end(e, 1, 0, "crash", "x".repeat(ExitRecords.MAX_DESCRIPTION + 10));
        end(e, 2, 4, "exit", null);
        e.exited(run("c.d", 5), 3, 0, "window-closed", null, 10002);
        // Still waiting for its death when the system server ends.
        e.attached(4, PKG, "a.b:p", 1004, UID);
        e.died(4, 1004);
        e.finishEnded();
        check(StateWriter.SYSTEM.flushFiles(30_000), "written");
        ExitRecords again = records(file);
        List<ExitRecords.Record> l = all(again);
        check(l.size() == 3, "read back: " + l);
        is(l.get(0), ExitRecords.REASON_UNKNOWN, 0, 0, null, "written by flush");
        check(l.get(0).processName.equals("a.b:p"), "process name kept");
        is(l.get(1), ExitRecords.REASON_EXIT_SELF, 0, 4, null, "read back exit");
        is(l.get(2), ExitRecords.REASON_CRASH, 0, 0, "x".repeat(ExitRecords.MAX_DESCRIPTION),
                "read back crash");
        check(l.get(1).timestamp == all(e).get(1).timestamp
                && l.get(1).importance == 400 && l.get(1).uid == UID
                && l.get(1).pid == 1002, "read back fields: " + l.get(1));
        // Start sequences begin again with sysd: they are other processes.
        is(end(again, 1, 8, "exit", null), ExitRecords.REASON_EXIT_SELF, 0, 8, null,
                "sequence 1 after a restart");

        // Uninstalled while one process is ending and one still runs.
        again.attached(10, PKG, PKG, 1010, UID);
        again.died(10, 1010);
        again.attached(11, PKG, PKG, 1011, UID);
        check(again.forgetPackage(PKG) == 4, "uninstall drops its records");
        again.exited(run(PKG, 1010), 10, 0, "stopped", null, UID);
        again.exited(run(PKG, 1011), 11, 0, "stopped", null, UID);
        again.died(11, 1011);
        Thread.sleep(PAIR_MS * 2);
        check(all(again).isEmpty(), "reports after the uninstall: " + all(again));
        again.finishEnded();
        check(StateWriter.SYSTEM.flushFiles(30_000), "written");
        ExitRecords third = records(file);
        check(all(third).isEmpty() && third.query(10002, "c.d", 0, 0).size() == 1,
                "the file after the uninstall");

        // Ended between removing the old file and renaming the new one.
        check(file.renameTo(new File(file.getPath() + ".new")), "rename");
        check(records(file).query(10002, "c.d", 0, 0).size() == 1, "the .new file is read");
        // A cut file is not trusted, and is replaced.
        byte[] b = Files.readAllBytes(new File(file.getPath() + ".new").toPath());
        try (FileOutputStream f = new FileOutputStream(file)) {
            f.write(b, 0, b.length - 3);
        }
        ExitRecords cut = records(file);
        check(cut.query(10002, "c.d", 0, 0).isEmpty(), "a cut file");
        end(cut, 1, 1, "exit", null);
        cut.finishEnded();
        check(StateWriter.SYSTEM.flushFiles(30_000), "written");
        check(all(records(file)).size() == 1, "written over the cut file");
    }

    public static void main(String[] args) throws Exception {
        // The directory the build gives (in its output), else a new temporary one.
        File dir = args.length > 0 ? new File(args[0])
                : Files.createTempDirectory("exit-records").toFile();
        order();
        causes();
        systemServer();
        queriesAndLimit();
        files(dir);
        if (sFailures > 0) {
            System.out.println(sFailures + " failure(s)");
            System.exit(1);
        }
        System.out.println("ExitRecordsTest: ok");
    }
}
