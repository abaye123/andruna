package org.andruna.remote;

import android.app.Application;
import android.os.Process;
import android.util.Log;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;

/**
 * Each process of the app reports, when it starts, what it is called in
 * every place that says so ("remote: main ...", "remote: :remote ...",
 * "remote: org.andruna.common ...").
 */
public class App extends Application {
    /** The process's name without the package's, "main" for the main one. */
    static String name() {
        String name = Application.getProcessName();
        String pkg = "org.andruna.remote";
        return name.equals(pkg) ? "main" : name.startsWith(pkg) ? name.substring(pkg.length())
                : name;
    }

    static void report(String what) {
        Log.w("Remote", "remote: " + name() + " " + what);
    }

    /** /proc/{@code pid}/cmdline to its first NUL, or why it cannot be read. */
    static String cmdline(String pid) {
        try {
            String s = new String(Files.readAllBytes(Paths.get("/proc/" + pid + "/cmdline")),
                    StandardCharsets.UTF_8);
            int end = s.indexOf('\0');
            return end < 0 ? s : s.substring(0, end);
        } catch (IOException e) {
            return e.getClass().getSimpleName();
        }
    }

    /** Starts a program that goes on by itself and holds this process's output. */
    static boolean program() throws IOException {
        return new ProcessBuilder("/system/bin/sh", "-c", "while :; do :; done").inheritIO()
                .start().isAlive();
    }

    /** The uid /proc says of the process {@code pid}, or -1. */
    static int uid(int pid) {
        try {
            for (String l : Files.readAllLines(Paths.get("/proc/" + pid + "/status"))) {
                if (l.startsWith("Uid:")) {
                    return Integer.parseInt(l.split("\\s+")[1]);
                }
            }
        } catch (IOException e) {
            // It ended.
        }
        return -1;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        report("starts in " + Process.myPid() + " uid " + Process.myUid() + " cmdline "
                + cmdline("self") + " app " + getApplicationInfo().processName + " data "
                + getDataDir());
    }
}
