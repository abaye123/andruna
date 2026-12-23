package org.andruna.server;

import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * Host test of {@link NotificationStore} and {@link NotificationText}; its
 * files go to the directory given. Exits 1 on a failure.
 */
public final class NotificationStoreTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static void store(Path dir) throws Exception {
        Path file = dir.resolve("notifications.bin");
        Files.createDirectories(dir);
        Files.deleteIfExists(file);
        NotificationStore s = new NotificationStore(file.toFile());
        check(s.load().isEmpty(), "nothing kept yet");
        Map<String, NotificationStore.App> apps = new LinkedHashMap<>();
        NotificationStore.App a = new NotificationStore.App();
        a.delegate = "com.example.push";
        a.channels.add(new byte[] {1, 2, 3});
        a.channels.add(new byte[0]);
        a.groups.add(new byte[] {4});
        a.shown.add(new NotificationStore.Shown(null, -7, "messages", false));
        NotificationStore.Shown clicked = new NotificationStore.Shown("תג", 8, null, true);
        clicked.autoCancel = true;
        clicked.content = new KeptIntent("com.example.other", 10_005, 2, 9, 1 << 26,
                new byte[] {5, 6});
        for (int i = 0; i < 2; i++) {
            clicked.presses.add(new NotificationStore.Press(i, 77 + i, i == 1,
                    i == 0 ? "text" : null, new KeptIntent("com.example.chat", 10_001, 1, i, 0,
                            new byte[i])));
        }
        a.shown.add(clicked);
        apps.put("com.example.chat", a);
        apps.put("com.example.empty", new NotificationStore.App());
        s.save(() -> apps);
        check(StateWriter.SYSTEM.flushFiles(30_000), "written");
        // Over an older file, as at every later change.
        s.save(() -> apps);
        check(StateWriter.SYSTEM.flushFiles(30_000), "written");
        Map<String, NotificationStore.App> back =
                new NotificationStore(file.toFile()).load();
        check(back.keySet().equals(java.util.Set.of("com.example.chat")), "an empty one is left out");
        NotificationStore.App b = back.get("com.example.chat");
        check("com.example.push".equals(b.delegate), "delegate");
        check(b.channels.size() == 2 && Arrays.equals(b.channels.get(0), new byte[] {1, 2, 3})
                && b.channels.get(1).length == 0, "channels");
        check(b.groups.size() == 1, "groups");
        NotificationStore.Shown first = b.shown.get(0);
        NotificationStore.Shown second = b.shown.get(1);
        check(first.tag == null && first.id == -7 && "messages".equals(first.channel)
                && !first.ongoing, "a shown notification without a tag");
        check("תג".equals(second.tag) && second.channel == null && second.ongoing, "an ongoing one");
        check(!first.autoCancel && first.content == null && first.presses.isEmpty(),
                "one that sends nothing");
        check(second.autoCancel && second.content.packageName.equals("com.example.other")
                && second.content.uid == 10_005 && second.content.type == 2
                && second.content.requestCode == 9 && second.content.flags == 1 << 26
                && Arrays.equals(second.content.intents, new byte[] {5, 6}), "what a click sends");
        check(second.presses.size() == 2 && second.presses.get(0).index == 0
                && second.presses.get(0).key == 77 && !second.presses.get(0).unlocked
                && "text".equals(second.presses.get(0).input)
                && second.presses.get(1).unlocked && second.presses.get(1).input == null
                && second.presses.get(1).intent.intents.length == 1, "its buttons");
        byte[] bytes = Files.readAllBytes(file);
        // The new file alone, as after a save cut between its two steps.
        Files.move(file, dir.resolve("notifications.bin.new"));
        check(s.load().size() == 1, "the new file stands in");
        Files.delete(dir.resolve("notifications.bin.new"));
        for (int cut : new int[] {0, 6, bytes.length - 1}) {
            Files.write(file, Arrays.copyOf(bytes, cut));
            check(s.load().isEmpty(), "cut at " + cut);
        }
    }

    /** A file of version 1, before a click was kept: nothing of it is lost. */
    private static void older(Path dir) throws Exception {
        java.io.ByteArrayOutputStream b = new java.io.ByteArrayOutputStream();
        java.io.DataOutputStream out = new java.io.DataOutputStream(b);
        out.writeInt(0x4e4f5446);
        out.writeInt(1);
        out.writeInt(1);
        out.writeUTF("com.example.chat");
        out.writeBoolean(false);
        out.writeInt(1);
        out.writeInt(2);
        out.write(new byte[] {8, 9});
        out.writeInt(0);
        out.writeInt(2);
        for (int id = 1; id <= 2; id++) {
            out.writeBoolean(false);
            out.writeInt(id);
            out.writeBoolean(true);
            out.writeUTF("messages");
            out.writeBoolean(false);
        }
        Path file = dir.resolve("older.bin");
        Files.write(file, b.toByteArray());
        NotificationStore.App a = new NotificationStore(file.toFile()).load()
                .get("com.example.chat");
        check(a != null && a.channels.size() == 1 && a.shown.size() == 2
                && a.shown.get(1).id == 2 && a.shown.get(1).content == null, "version 1");
    }

    /** The newest notifications keep their intents, up to the limit. */
    private static void limit() {
        int size = NotificationStore.MAX_INTENTS / 4;
        java.util.List<NotificationStore.Shown> shown = new java.util.ArrayList<>();
        for (int i = 0; i < 6; i++) {
            NotificationStore.Shown s = new NotificationStore.Shown(null, i, "c", false);
            s.content = new KeptIntent("com.example.chat", 10_001, 2, i, 0, new byte[size / 2]);
            s.presses.add(new NotificationStore.Press(0, 0, false, null,
                    new KeptIntent("com.example.chat", 10_001, 1, i, 0, new byte[size / 2])));
            shown.add(s);
        }
        NotificationStore.limit(shown);
        for (int i = 0; i < 6; i++) {
            NotificationStore.Shown s = shown.get(i);
            boolean kept = i >= 2;
            check((s.content != null) == kept && s.presses.size() == (kept ? 1 : 0),
                    "intents of notification " + i);
        }
        NotificationStore.limit(new java.util.ArrayList<>());
    }

    private static void text() {
        check(NotificationText.body("short", "the whole text", null, null).equals("the whole text"),
                "big text");
        check(NotificationText.body("2 new", null, new CharSequence[] {"a", null, "", "b"}, null)
                .equals("a\nb"), "inbox lines");
        check(NotificationText.body("text", "", new CharSequence[0], "ticker").equals("text"), "text");
        check(NotificationText.body(null, null, null, "ticker").equals("ticker"), "ticker");
        check(NotificationText.body(null, null, null, null).isEmpty(), "nothing");
        check(NotificationText.progress(0, 0, false) == null, "no progress");
        check("busy".equals(NotificationText.progress(0, 0, true)), "indeterminate");
        check("425".equals(NotificationText.progress(17, 40, false)), "17 of 40");
        check("1000".equals(NotificationText.progress(90, 40, false)), "past the end");
        check("0".equals(NotificationText.progress(-1, 40, false)), "before the start");
        check("999".equals(NotificationText.progress(Integer.MAX_VALUE - 1, Integer.MAX_VALUE, false)),
                "no overflow, and not done before it is");
    }

    public static void main(String[] args) throws Exception {
        store(Path.of(args[0]));
        older(Path.of(args[0]));
        limit();
        text();
        System.out.println("notification store and text, " + sFailures + " failures");
        if (sFailures != 0) {
            System.exit(1);
        }
    }
}
