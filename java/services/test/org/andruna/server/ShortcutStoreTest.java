package org.andruna.server;

import java.io.File;
import java.io.FileOutputStream;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** Host test of ShortcutStore: apps' dynamic shortcuts kept across runs. */
public final class ShortcutStoreTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    /** Has the writer bring the files up to date. */
    private static void written() {
        check(StateWriter.SYSTEM.flushFiles(30_000), "written");
    }

    public static void main(String[] args) throws Exception {
        File dir = new File(args[0]);
        dir.mkdirs();
        File f = new File(dir, "shortcuts.bin");
        f.delete();
        ShortcutStore s = new ShortcutStore(f);
        check(s.load().isEmpty(), "no file");

        byte[] a = {1, 2, 3};
        byte[] b = new byte[500];
        Arrays.fill(b, (byte) 9);
        Map<String, ShortcutStore.Entry> m = new LinkedHashMap<>();
        m.put("org.example.b", new ShortcutStore.Entry(10_002, List.of(b, a)));
        m.put("org.example.empty", new ShortcutStore.Entry(10_003, List.of()));
        m.put("org.example.a", new ShortcutStore.Entry(10_001, List.of(a)));
        s.save(m);
        written();

        Map<String, ShortcutStore.Entry> r = new ShortcutStore(f).load();
        check(r.size() == 2, "packages without shortcuts are not kept: " + r.keySet());
        check(List.copyOf(r.keySet()).equals(List.of("org.example.b", "org.example.a")),
                "package order");
        ShortcutStore.Entry eb = r.get("org.example.b");
        check(eb.uid == 10_002 && eb.shortcuts.size() == 2
                && Arrays.equals(eb.shortcuts.get(0), b)
                && Arrays.equals(eb.shortcuts.get(1), a), "shortcut order and bytes");
        check(r.get("org.example.a").uid == 10_001, "uid");
        check(!new File(dir, "shortcuts.bin.new").exists(), "no temporary file left");

        // Replaced whole.
        s.save(Map.of("org.example.a", new ShortcutStore.Entry(10_001, List.of(b))));
        written();
        r = s.load();
        check(r.size() == 1 && Arrays.equals(r.get("org.example.a").shortcuts.get(0), b),
                "replaced");

        // A cut or foreign file is not trusted.
        byte[] whole = java.nio.file.Files.readAllBytes(f.toPath());
        try (FileOutputStream out = new FileOutputStream(f)) {
            out.write(whole, 0, whole.length - 3);
        }
        check(s.load().isEmpty(), "cut file");
        try (FileOutputStream out = new FileOutputStream(f)) {
            out.write(new byte[] {0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0});
        }
        check(s.load().isEmpty(), "foreign file");

        // A null store keeps nothing.
        new ShortcutStore(null).save(m);
        check(new ShortcutStore(null).load().isEmpty(), "null store");

        // A save cut between removing the old file and renaming the new
        // one: the new file is read.
        File cut = new File(dir, "cut.bin");
        new ShortcutStore(cut).save(Map.of("org.example.c",
                new ShortcutStore.Entry(10_004, List.of(a))));
        written();
        check(cut.renameTo(new File(dir, "cut.bin.new")), "rename to .new");
        Map<String, ShortcutStore.Entry> rc = new ShortcutStore(cut).load();
        check(rc.size() == 1 && rc.get("org.example.c").uid == 10_004,
                "the .new file is read when the file is gone");
        System.out.println("ShortcutStoreTest: ok");
    }
}
