package org.andruna.ndkfonts;

import android.app.Activity;
import android.graphics.Paint;
import android.graphics.Typeface;
import android.graphics.fonts.Font;
import android.graphics.fonts.SystemFonts;
import android.graphics.text.PositionedGlyphs;
import android.graphics.text.TextRunShaper;
import android.os.Bundle;
import android.os.Process;
import android.util.Log;

import java.io.File;
import java.util.Arrays;
import java.util.Set;
import java.util.TreeSet;

/**
 * The NDK's system fonts beside Java's (src/jni/ndkfonts.c). Each step is
 * one line of the log; crates/andruna-sysd/tests/ndk_fonts_app.rs reads them.
 */
public class MainActivity extends Activity {
    static void report(String s) {
        Log.w("NdkFonts", "ndkfonts: " + s);
    }

    private interface Step {
        Object run() throws Exception;
    }

    static void step(String name, Step s) {
        try {
            report(name + ": " + s.run());
        } catch (Throwable e) {
            report(name + ": " + e);
        }
    }

    static native String listed();

    static native String match(String family, int weight, String text);

    static native String permission(String name, int pid, int uid);

    static String nameOf(Font f) {
        return f.getFile().getPath() + "#" + f.getTtcIndex();
    }

    /** The font Java draws the first letter of `text` with. */
    static String drawn(String family, int weight, String text, int end) {
        Paint p = new Paint();
        p.setTypeface(Typeface.create(Typeface.create(family, Typeface.NORMAL), weight, false));
        PositionedGlyphs g = TextRunShaper.shapeTextRun(text, 0, end, 0, text.length(), 0, 0,
                false, p);
        return nameOf(g.getFont(0));
    }

    /** The matcher's font against Java's, its weight and its part of the text. */
    static String compare(String family, int weight, String text, int end) {
        String[] m = match(family, weight, text).split(" ", 2);
        String java = drawn(family, weight, text, end);
        return (m[0].equals(java) ? "as in Java" : m[0] + " and " + java) + ", " + m[1];
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            run();
            report("ready");
        }, "ndkfonts").start();
    }

    void run() {
        step("load", () -> {
            System.loadLibrary("ndkfonts");
            return "ok";
        });
        step("listed", () -> {
            Set<String> ndk = new TreeSet<>(Arrays.asList(listed().split("\n")));
            Set<String> java = new TreeSet<>();
            for (Font f : SystemFonts.getAvailableFonts()) {
                java.add(nameOf(f));
            }
            int absent = 0;
            for (String s : ndk) {
                if (!new File(s.substring(0, s.lastIndexOf('#'))).canRead()) {
                    absent++;
                }
            }
            return (ndk.equals(java) ? "as in Java" : ndk + " and " + java) + ", more than one "
                    + (ndk.size() > 1) + ", absent " + absent;
        });
        step("latin", () -> compare("sans-serif", 400, "hello", 5));
        step("bold", () -> compare("sans-serif", 700, "hello", 5));
        step("serif", () -> compare("serif", 400, "hello", 5));
        step("no family", () -> compare("no-such-family", 400, "hello", 5));
        step("hebrew", () -> compare("sans-serif", 400, "\u05e9\u05dc\u05d5\u05dd", 4));
        // Another font from the second letter on.
        step("emoji", () -> compare("sans-serif", 400, "a\ud83d\ude00", 1));
        int pid = Process.myPid();
        int uid = Process.myUid();
        step("granted", () -> permission("android.permission.INTERNET", pid, uid));
        step("not asked for", () -> permission("android.permission.CAMERA", pid, uid));
        step("unknown", () -> permission("org.andruna.NONE", pid, uid));
    }
}
