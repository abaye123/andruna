package org.andruna.server;

import java.io.File;
import java.io.FileWriter;
import java.io.Writer;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;

/**
 * Host test of {@link ReceiverIndex}: a package is read once for each state
 * of its files, also across restarts. The argument is a directory for its
 * file. Run by {@code python java/services/build.py --test}; exits 1 on a
 * failure.
 */
public final class ReceiverIndexTest {
    private static int sFailures;

    private static void same(Object got, Object want, String what) {
        if (!Objects.equals(got, want)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", not " + want);
        }
    }

    /** Packages with stamps and actions; counts what was read. */
    private static final class Apks implements ReceiverIndex.Source {
        final Map<String, String> stamps = new HashMap<>();
        final Map<String, Set<String>> actions = new HashMap<>();
        final List<String> read = new ArrayList<>();

        void put(String name, String stamp, String... a) {
            stamps.put(name, stamp);
            actions.put(name, Set.of(a));
        }

        @Override
        public String stamp(String packageName) {
            return stamps.get(packageName);
        }

        @Override
        public Set<String> actions(String packageName) {
            read.add(packageName);
            return actions.get(packageName);
        }
    }

    public static void main(String[] args) throws Exception {
        File file = new File(args[0], "receivers.txt");
        Apks apks = new Apks();
        apks.put("a", "base.apk:1:1", "BOOT", "TIME");
        apks.put("b", "base.apk:2:1");
        apks.put("c", "base.apk:3:1", "TIME");
        ReceiverIndex x = new ReceiverIndex(file, apks);
        same(x.mayReceive("a", "BOOT"), true, "a takes it");
        same(x.mayReceive("b", "BOOT"), false, "b has no receiver");
        same(x.mayReceive("c", "BOOT"), false, "c takes another");
        same(x.mayReceive("a", "TIME"), true, "its second action");
        same(x.mayReceive("a", null), true, "without an action");
        same(x.mayReceive("b", null), false, "without an action and receiver");
        same(x.mayReceive("gone", "BOOT"), true, "an unreadable one is not left out");
        same(apks.read, List.of("a", "b", "c"), "each read once");
        x.save();
        same(StateWriter.SYSTEM.flushFiles(30_000), true, "written");

        // The next system server reads none of them, and one that was
        // updated meanwhile again.
        apks.read.clear();
        apks.put("c", "base.apk:3:2", "BOOT");
        x = new ReceiverIndex(file, apks);
        same(x.mayReceive("a", "BOOT"), true, "kept");
        same(x.mayReceive("b", "BOOT"), false, "kept as none");
        same(x.mayReceive("c", "BOOT"), true, "updated while nothing ran");
        same(apks.read, List.of("c"), "only the updated one is read");

        // Updated and removed while it runs.
        apks.read.clear();
        apks.put("a", "base.apk:9:9", "OTHER");
        same(x.mayReceive("a", "BOOT"), true, "not looked at again for each broadcast");
        x.forget("a");
        same(x.mayReceive("a", "BOOT"), false, "after its change");
        apks.stamps.remove("c");
        x.forget("c");
        x.save();
        same(StateWriter.SYSTEM.flushFiles(30_000), true, "written");
        apks.put("c", "base.apk:3:2", "BOOT");
        apks.read.clear();
        x = new ReceiverIndex(file, apks);
        same(x.mayReceive("a", "OTHER"), true, "the change is kept");
        same(x.mayReceive("c", "BOOT"), true, "installed again");
        same(apks.read, List.of("c"), "a removed one was dropped");

        // A cut file is not trusted.
        x.save();
        same(StateWriter.SYSTEM.flushFiles(30_000), true, "written");
        try (Writer w = new FileWriter(file)) {
            w.write("receivers 1\na\tbase.apk:9:9\n");
        }
        apks.read.clear();
        x = new ReceiverIndex(file, apks);
        same(x.mayReceive("a", "OTHER"), true, "read again");
        same(apks.read, List.of("a"), "from the package");
        if (sFailures > 0) {
            System.out.println(sFailures + " failures");
            System.exit(1);
        }
        System.out.println("ReceiverIndexTest ok");
    }
}
