package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Host test of {@link NotificationCodec}: the lines it writes for fixed
 * notifications must equal crates/andruna-sysd/tests/golden/v1-notify.txt,
 * which sysd's parser test reads with the same fields
 * (crates/andruna-sysd/tests/notify_lines.rs). {@code ANDRUNA_BLESS=1}
 * rewrites the file after an intended change. Run by {@code python
 * java/services/build.py --test}; exits 1 on a failure.
 */
public final class NotificationCodecTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    /** A PNG signature and an empty IEND chunk: the smallest bytes sent as an icon. */
    static final byte[] PNG = {
        (byte) 0x89, 'P', 'N', 'G', 0x0d, 0x0a, 0x1a, 0x0a,
        0, 0, 0, 0, 'I', 'E', 'N', 'D', (byte) 0xae, 0x42, 0x60, (byte) 0x82,
    };

    static Map<String, String> cases() {
        Map<String, String> m = new LinkedHashMap<>();
        NotificationCodec.Posted full = new NotificationCodec.Posted(
                "com.example.chat", 7, "", "messages", 3, "com.example.chat.MainActivity",
                "שלום", "hi there");
        full.smallIcon = NotificationCodec.resourceIcon("com.example.chat", 0x7f080012);
        full.largeIcon = NotificationCodec.imageIcon(PNG, true);
        full.color = 0xff00aa55;
        full.subText = "dana@example.com";
        full.picture = PNG;
        full.progress = "425";
        full.alertOnce = true;
        m.put("notify.full", NotificationCodec.notifyLine(full));
        NotificationCodec.Posted bare = new NotificationCodec.Posted(
                "org.example.app", -5, "t 1", "", 9, "not a class", "", "");
        // What cannot be sent is left out.
        bare.smallIcon = NotificationCodec.resourceIcon("not a package", 0x7f080012);
        bare.largeIcon = NotificationCodec.imageIcon(
                new byte[NotificationCodec.MAX_ICON + 1], false);
        bare.picture = new byte[NotificationCodec.MAX_PICTURE + 1];
        bare.subText = "";
        m.put("notify.bare", NotificationCodec.notifyLine(bare));
        NotificationCodec.Posted busy = new NotificationCodec.Posted(
                "org.example.app", 2, "", "c", 2, null, "Copying", "");
        busy.smallIcon = NotificationCodec.resourceIcon("android", 0x01080081);
        busy.largeIcon = NotificationCodec.imageIcon(PNG, false);
        busy.progress = "busy";
        m.put("notify.busy", NotificationCodec.notifyLine(busy));
        NotificationCodec.Posted actions = new NotificationCodec.Posted(
                "com.example.chat", 8, "", "messages", 3, null, "Dana", "hi");
        actions.actions.add(new NotificationCodec.Action(0, "Reply", "Message Dana"));
        actions.actions.add(new NotificationCodec.Action(2, "סמן כנקרא", null));
        actions.actions.add(new NotificationCodec.Action(255, "Note", ""));
        actions.actions.add(new NotificationCodec.Action(3, "a".repeat(255) + "é", null));
        actions.actions.add(new NotificationCodec.Action(4, "<&\">;=", null));
        actions.actions.add(new NotificationCodec.Action(5, "Beyond Windows' five", null));
        m.put("notify.actions", NotificationCodec.notifyLine(actions));
        m.put("notify.cut", NotificationCodec.notifyLine(new NotificationCodec.Posted(
                "org.example.app", 1, null, "c", 0, null, "x".repeat(1023) + "é", "y")));
        m.put("unnotify.plain", NotificationCodec.unnotifyLine("com.example.chat", 7, ""));
        m.put("unnotify.tag", NotificationCodec.unnotifyLine("org.example.app", -5, "t 1"));
        m.put("toast.text", NotificationCodec.toastLine("com.example.chat", "Saved \u2713", 2000));
        m.put("toast.cancel", NotificationCodec.toastCancelLine("com.example.chat"));
        return m;
    }

    public static void main(String[] args) throws Exception {
        Path golden = Path.of(args[0]);
        Map<String, String> cases = cases();
        if ("1".equals(System.getenv("ANDRUNA_BLESS"))) {
            List<String> out = new ArrayList<>();
            out.add("# The system server's notification lines on sysd's control channel (ADR 0096).");
            out.add("# <name> <line>; the cases are in java/services/test/.../NotificationCodecTest.java");
            out.add("# and crates/andruna-sysd/tests/notify_lines.rs. Written by the Java test with");
            out.add("# ANDRUNA_BLESS=1; do not edit by hand.");
            for (Map.Entry<String, String> e : cases.entrySet()) {
                out.add(e.getKey() + " " + e.getValue());
            }
            Files.writeString(golden, String.join("\n", out) + "\n", StandardCharsets.UTF_8);
            System.out.println("blessed " + golden);
            return;
        }
        Map<String, String> file = new LinkedHashMap<>();
        for (String line : Files.readAllLines(golden, StandardCharsets.UTF_8)) {
            if (line.isBlank() || line.startsWith("#")) {
                continue;
            }
            int sp = line.indexOf(' ');
            file.put(line.substring(0, sp), line.substring(sp + 1));
        }
        check(file.keySet().equals(cases.keySet()), "the golden file has the same cases");
        for (Map.Entry<String, String> e : cases.entrySet()) {
            check(e.getValue().equals(file.get(e.getKey())), e.getKey() + ": " + e.getValue());
        }
        // The cut title ends before the two-byte character at the limit.
        String cut = cases.get("notify.cut").split(" ")[7];
        check(cut.length() == 2 * 1023, "title cut at a character boundary");
        // An update that puts another action at the same place changes its key.
        int key = new NotificationCodec.Action(0, "Reply", "").key;
        check(key == new NotificationCodec.Action(1, "Reply", "").key, "the key is the action's");
        check(key != new NotificationCodec.Action(0, "Reply", null).key, "with and without text");
        check(key != new NotificationCodec.Action(0, "Delete", "").key, "another title");
        check(NotificationCodec.isPackageName("com.example.chat"), "package name");
        check(!NotificationCodec.isPackageName("com..x"), "empty segment");
        check(!NotificationCodec.isPackageName("com.ex ample"), "space");
        System.out.println(cases.size() + " notification lines, " + sFailures + " failures");
        if (sFailures != 0) {
            System.exit(1);
        }
    }
}
