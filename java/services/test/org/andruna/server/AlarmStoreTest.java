package org.andruna.server;

import java.io.File;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.List;

/**
 * Host test of {@link AlarmStore} (ADR 0234): no, one and several alarms
 * come back as they were, and a cut file gives none. Run by
 * {@code python java/services/build.py --test} with a directory; exits 1 on
 * a failure.
 */
public final class AlarmStoreTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static AlarmStore.Record record(String pkg, long wall, long clock, boolean show) {
        AlarmStore.Sent s = new AlarmStore.Sent("org.example.creator", 10_009, 1, 7,
                0x4000000, new byte[] {1, 2, 3});
        return new AlarmStore.Record(pkg, 10_001, 0, wall, 60_000, 1, s, clock,
                show ? new AlarmStore.Sent(pkg, 10_001, 2, 8, 0, new byte[0]) : null);
    }

    private static boolean same(AlarmStore.Sent a, AlarmStore.Sent b) {
        return a == null ? b == null : b != null && a.type == b.type
                && a.packageName.equals(b.packageName) && a.uid == b.uid
                && a.requestCode == b.requestCode && a.flags == b.flags
                && Arrays.equals(a.intents, b.intents);
    }

    private static boolean same(AlarmStore.Record a, AlarmStore.Record b) {
        return a.packageName.equals(b.packageName) && a.uid == b.uid && a.type == b.type
                && a.wallMs == b.wallMs && a.interval == b.interval && a.start == b.start
                && same(a.operation, b.operation) && a.clockMs == b.clockMs
                && same(a.show, b.show);
    }

    public static void main(String[] args) throws Exception {
        File file = new File(args[0], "alarms.bin");
        List<List<AlarmStore.Record>> states = List.of(
                List.of(record("org.example.a", 1_700_000_000_000L, -1, false)),
                List.of(record("org.example.a", 1, -1, false), record("org.example.b", 2, 3, true),
                        record("org.example.a", 4, 5, false)),
                List.of());
        check(new AlarmStore(file).load().isEmpty(), "no file");
        for (List<AlarmStore.Record> want : states) {
            new AlarmStore(file).save(() -> want);
            check(StateWriter.SYSTEM.flushFiles(30_000), "written");
            List<AlarmStore.Record> have = new AlarmStore(file).load();
            boolean ok = have.size() == want.size();
            for (int i = 0; ok && i < want.size(); i++) {
                ok = same(want.get(i), have.get(i));
            }
            check(ok, want.size() + " alarm(s) come back");
        }
        new AlarmStore(file).save(() -> states.get(1));
        check(StateWriter.SYSTEM.flushFiles(30_000), "written");
        byte[] b = Files.readAllBytes(file.toPath());
        Files.write(file.toPath(), Arrays.copyOf(b, b.length - 1));
        check(new AlarmStore(file).load().isEmpty(), "a cut file gives none");
        check(!AlarmStore.fits(new AlarmStore.Sent("p", 1, 1, 0, 0,
                new byte[(1 << 20) + 1])),
                "too large to keep");
        if (sFailures > 0) {
            System.out.println(sFailures + " failure(s)");
            System.exit(1);
        }
        System.out.println("AlarmStoreTest: ok");
    }
}
