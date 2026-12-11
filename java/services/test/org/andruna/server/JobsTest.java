package org.andruna.server;

import java.io.File;
import java.io.FileOutputStream;
import java.util.Arrays;
import java.util.List;

/** Host test of JobConstraints and JobStore. */
public final class JobsTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    public static void main(String[] args) throws Exception {
        constraints();
        store(new File(args[0]));
        System.out.println("JobsTest: ok");
    }

    private static void constraints() {
        // Charging: AC power, when the power state is known.
        check(JobConstraints.charging(true, true), "on AC");
        check(!JobConstraints.charging(true, false), "on battery");
        check(!JobConstraints.charging(false, true), "unknown");
        // Battery not low.
        check(JobConstraints.batteryNotLow(true, true, 5), "low but charging");
        check(JobConstraints.batteryNotLow(true, false, -1), "no battery");
        check(JobConstraints.batteryNotLow(true, false, 16), "16%");
        check(!JobConstraints.batteryNotLow(true, false, 15), "15% is low");
        check(!JobConstraints.batteryNotLow(true, false, 3), "3%");
        check(!JobConstraints.batteryNotLow(false, true, 100), "unknown");
        // Storage: 5% of the volume, at most 500 MiB.
        long gib = 1024L * 1024 * 1024;
        check(JobConstraints.lowStorageBytes(4 * gib) == 4 * gib * 5 / 100, "small volume");
        check(JobConstraints.lowStorageBytes(1000 * gib) == 500L * 1024 * 1024, "capped");
        check(JobConstraints.storageNotLow(10 * gib, 1000 * gib), "10 GiB free");
        check(!JobConstraints.storageNotLow(400L * 1024 * 1024, 1000 * gib), "400 MiB free");
        check(!JobConstraints.storageNotLow(gib, 0), "unknown volume");
    }

    /** Has the writer bring the files up to date. */
    private static void written() {
        check(StateWriter.SYSTEM.flushFiles(30_000), "written");
    }

    private static void store(File dir) throws Exception {
        dir.mkdirs();
        File f = new File(dir, "jobs.bin");
        f.delete();
        JobStore s = new JobStore(f);
        check(s.load().isEmpty(), "no file");
        byte[] a = {1, 2, 3, 4};
        byte[] b = new byte[300];
        Arrays.fill(b, (byte) 7);
        s.save(List.of(
                new JobStore.Record("org.example.a", 10_001, null, 1000L, Long.MAX_VALUE, 0, a),
                new JobStore.Record("org.example.b", 10_002, "sync", 2000L, 9000L, 3, b)));
        written();
        List<JobStore.Record> r = new JobStore(f).load();
        check(r.size() == 2, "two records: " + r.size());
        check(r.get(0).packageName.equals("org.example.a") && r.get(0).uid == 10_001
                && r.get(0).namespace == null && r.get(0).earliestWallMs == 1000L
                && r.get(0).deadlineWallMs == Long.MAX_VALUE && r.get(0).failures == 0
                && Arrays.equals(r.get(0).info, a), "first record");
        check(r.get(1).namespace.equals("sync") && r.get(1).deadlineWallMs == 9000L
                && r.get(1).failures == 3 && Arrays.equals(r.get(1).info, b), "second record");
        check(!new File(dir, "jobs.bin.new").exists(), "no temporary file left");
        // Saving fewer replaces the file.
        s.save(List.of());
        written();
        check(s.load().isEmpty(), "emptied");
        // A cut or foreign file is not trusted.
        s.save(List.of(new JobStore.Record("org.example.a", 1, null, 1, 2, 0, a)));
        written();
        byte[] whole = java.nio.file.Files.readAllBytes(f.toPath());
        try (FileOutputStream out = new FileOutputStream(f)) {
            out.write(whole, 0, whole.length - 2);
        }
        check(s.load().isEmpty(), "cut file");
        try (FileOutputStream out = new FileOutputStream(f)) {
            out.write(new byte[] {0, 0, 0, 1, 0, 0, 0, 1});
        }
        check(s.load().isEmpty(), "foreign file");
        // Time conversions keep "none".
        check(JobStore.toWall(Long.MAX_VALUE, 5, 100) == Long.MAX_VALUE, "max to wall");
        check(JobStore.toElapsed(Long.MAX_VALUE, 5, 100) == Long.MAX_VALUE, "max to elapsed");
        check(JobStore.toWall(15, 5, 100) == 110, "to wall");
        check(JobStore.toElapsed(110, 50, 100) == 60, "to elapsed");
        // A null store keeps nothing.
        new JobStore(null).save(List.of(new JobStore.Record("x", 1, null, 1, 2, 0, a)));
        check(new JobStore(null).load().isEmpty(), "null store");
        // A save cut between removing the old file and renaming the new
        // one: the new file is read.
        File cut = new File(dir, "cut.bin");
        new JobStore(cut).save(List.of(new JobStore.Record("org.example.c", 10_003, null, 5,
                6, 0, a)));
        written();
        check(cut.renameTo(new File(dir, "cut.bin.new")), "rename to .new");
        List<JobStore.Record> rc = new JobStore(cut).load();
        check(rc.size() == 1 && rc.get(0).packageName.equals("org.example.c"),
                "the .new file is read when the file is gone");
    }
}
