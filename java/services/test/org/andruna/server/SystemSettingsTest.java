package org.andruna.server;

import java.io.File;
import java.io.IOException;
import java.nio.file.Files;

/** {@link SystemSettings}: the kept values. */
public final class SystemSettingsTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    /** Has the file itself brought up to date: the test reads and changes it. */
    private static void written() {
        try {
            check(StateWriter.SYSTEM.flush(30_000)
                    && StateWriter.SYSTEM.settler().await(60_000), "written");
        } catch (InterruptedException e) {
            throw new AssertionError(e);
        }
    }

    public static void main(String[] args) throws IOException {
        File dir = new File(args[0]);
        Files.createDirectories(dir.toPath());
        File file = new File(dir, "system-settings.txt");
        Files.deleteIfExists(file.toPath());

        SystemSettings s = new SystemSettings(file);
        check(s.get("volume_ring") == null, "nothing is set");
        check(!s.put("a.b", "volume_ring", null), "no value before and after");
        check(s.put("a.b", "volume_ring", "5"), "set");
        check(!s.put("c.d", "volume_ring", "5"), "the same value again");
        check(s.put("a.b", "ringtone", "content://x/1 2\nא%"), "any text");
        check(s.put("a.b", "empty", ""), "an empty value is a value");

        written();
        s = new SystemSettings(file);
        check("5".equals(s.get("volume_ring")), "kept");
        check("content://x/1 2\nא%".equals(s.get("ringtone")), "kept as it was");
        check("".equals(s.get("empty")), "kept empty");
        check(s.put("a.b", "ringtone", null), "removed");
        written();
        check(new SystemSettings(file).get("ringtone") == null, "stays removed");

        // What a device has before anyone writes: an app reads and keeps it
        // before it changes it.
        check("60000".equals(s.get("screen_off_timeout")), "the platform's default");
        check(!s.put("a.b", "screen_off_timeout", "60000"), "the default again");
        check(s.put("a.b", "screen_off_timeout", "120000"), "another value");
        check("120000".equals(s.get("screen_off_timeout")), "the written one");
        check(s.put("a.b", "screen_off_timeout", null)
                && "60000".equals(s.get("screen_off_timeout")), "the default is back");

        // Windows' clock, until an app writes the setting.
        check(s.get("time_12_24") == null, "no clock yet");
        check(s.setClock("24") && "24".equals(s.get("time_12_24")), "Windows' clock");
        check(!s.setClock("24"), "the same clock again");
        check(s.put("a.b", "time_12_24", "12"), "an app's");
        check(!s.setClock("-") && "12".equals(s.get("time_12_24")), "the app's stays");
        check(s.put("a.b", "time_12_24", null) && s.get("time_12_24") == null, "neither");

        // One app cannot fill the table; another still can write.
        String big = "x".repeat(SystemSettings.MAX_PER_PACKAGE - 200);
        check(s.put("a.b", "big", big), "up to the limit");
        boolean refused = false;
        try {
            s.put("a.b", "more", "y".repeat(400));
        } catch (IllegalStateException e) {
            refused = true;
        }
        check(refused && s.get("more") == null, "over the limit");
        check(s.put("a.b", "big", big + "y"), "its own value is not counted twice");
        check(s.put("c.d", "more", "y".repeat(400)), "another package");

        written();
        Files.writeString(file.toPath(), "something else\nvolume_ring a.b 5\n");
        check(new SystemSettings(file).get("volume_ring") == null, "an unknown file");

        for (String[] ok : new String[][] {{"dtmf_tone", "1"}, {"screen_off_timeout", "60000"},
                {"font_scale", "1.15"}, {"user_rotation", "3"}, {"time_12_24", "24"},
                {"screen_brightness", "128"}, {"ringtone", "content://a/1"},
                {"dtmf_tone", null}}) {
            check(SystemSettings.valid(ok[0], ok[1]), ok[0] + "=" + ok[1]);
        }
        for (String[] no : new String[][] {{"dtmf_tone", "7"}, {"screen_off_timeout", "-1"},
                {"screen_off_timeout", "soon"}, {"font_scale", "90"}, {"user_rotation", "4"},
                {"time_12_24", "13"}}) {
            check(!SystemSettings.valid(no[0], no[1]), no[0] + "=" + no[1]);
        }
        System.out.println("SystemSettingsTest: ok");
    }
}
