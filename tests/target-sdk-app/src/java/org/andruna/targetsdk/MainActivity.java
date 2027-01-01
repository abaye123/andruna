package org.andruna.targetsdk;

import android.app.Activity;
import android.content.pm.PackageInfo;
import android.os.Bundle;
import android.os.Parcelable;
import android.util.Log;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.lang.reflect.Field;
import java.nio.charset.StandardCharsets;

/**
 * What the runtime, libc and the kernel do by the app's target SDK, one line
 * in the log for each ("target: ..."): the same code is built for API 28
 * and for the current one. Also a shell that the app keeps open.
 */
public class MainActivity extends Activity {
    private interface Step {
        String run() throws Exception;
    }

    private static final Object OWN = new Object();

    private static void step(String name, Step s) {
        String line;
        try {
            line = s.run();
        } catch (Throwable t) {
            line = "threw " + t.getClass().getName();
        }
        Log.w("TargetSdk", "target: " + name + " " + line);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        // As repackaged apps do to PackageInfo.CREATOR at their start.
        step("platform field", () -> {
            Field f = PackageInfo.class.getField("CREATOR");
            f.setAccessible(true);
            Parcelable.Creator<?> was = PackageInfo.CREATOR;
            f.set(null, was);
            return "set";
        });
        step("own field", () -> {
            Field f = MainActivity.class.getDeclaredField("OWN");
            f.setAccessible(true);
            f.set(null, new Object());
            return "set";
        });
        step("own program", () -> {
            File program = new File(getFilesDir(), "program");
            try (OutputStream out = new FileOutputStream(program)) {
                out.write("#!/system/bin/sh\nexit 5\n".getBytes(StandardCharsets.UTF_8));
            }
            program.setExecutable(true);
            try {
                return "ended " + new ProcessBuilder(program.getPath()).start().waitFor();
            } catch (IOException e) {
                return "refused";
            }
        });
        // What a root shell library writes to a shell it keeps, for its answer.
        step("kept shell", () -> {
            Process sh = new ProcessBuilder("sh").redirectErrorStream(true).start();
            Thread limit = new Thread(() -> {
                try {
                    Thread.sleep(20000);
                } catch (InterruptedException e) {
                    return;
                }
                sh.destroy();
            });
            limit.start();
            try (OutputStream in = sh.getOutputStream();
                    BufferedReader out = new BufferedReader(
                            new InputStreamReader(sh.getInputStream()))) {
                in.write(("echo Started\n"
                        + "(echo -17 > /proc/$$/oom_adj) &> /dev/null\n"
                        + "echo $(echo a b | while read x y; do echo $y; done)\n"
                        + "echo token $?\n").getBytes(StandardCharsets.UTF_8));
                in.flush();
                StringBuilder all = new StringBuilder();
                String l;
                while ((l = out.readLine()) != null) {
                    all.append(l).append('|');
                    if (l.startsWith("token")) break;
                }
                return all.toString();
            } finally {
                limit.interrupt();
                sh.destroy();
            }
        });
        Log.w("TargetSdk", "target: ready");
        finish();
    }
}
