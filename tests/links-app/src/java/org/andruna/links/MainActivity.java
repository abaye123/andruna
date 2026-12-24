package org.andruna.links;

import android.app.Activity;
import android.os.Bundle;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.util.Log;

import java.io.File;
import java.io.IOException;
import java.nio.file.FileVisitOption;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.util.List;
import java.util.stream.Collectors;
import java.util.stream.Stream;

/**
 * Symbolic links in the app's own directory, by android.system.Os,
 * java.nio.file and java.io.File: how programs unpacked by an app, caches
 * and profile directories use them. Each step is one line of the log;
 * crates/andruna-sysd/tests/links_app.rs reads them.
 */
public class MainActivity extends Activity {
    static void report(String s) {
        Log.w("Links", "links: " + s);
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

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            run();
            report("ready");
        }, "links").start();
    }

    void run() {
        Path dir = getFilesDir().toPath();
        String base = dir.toString();
        step("make", () -> {
            Files.createDirectories(dir.resolve("v1/lib"));
            Files.write(dir.resolve("v1/lib/data"), "first".getBytes());
            Os.symlink("v1", base + "/current");
            Files.createSymbolicLink(dir.resolve("data"), dir.resolve("current/lib/data"));
            return "ok";
        });
        step("read", () -> new String(Files.readAllBytes(dir.resolve("data"))) + " by "
                + Os.readlink(base + "/current") + " and "
                + dir.relativize(Files.readSymbolicLink(dir.resolve("data"))));
        step("kind", () -> {
            int mode = Os.lstat(base + "/current").st_mode;
            return OsConstants.S_ISLNK(mode) + " " + Files.isSymbolicLink(dir.resolve("data"))
                    + " " + Files.isDirectory(dir.resolve("current")) + " "
                    + Files.isDirectory(dir.resolve("current"), LinkOption.NOFOLLOW_LINKS) + " "
                    + Os.lstat(base + "/current").st_size;
        });
        step("canonical", () -> new File(base, "data").getCanonicalPath()
                .equals(dir.toRealPath() + "/v1/lib/data"));
        step("walk", () -> walk(dir) + " | " + walk(dir, FileVisitOption.FOLLOW_LINKS));
        // How an update of unpacked files is put in place at once.
        step("switch", () -> {
            Files.createDirectories(dir.resolve("v2/lib"));
            Files.write(dir.resolve("v2/lib/data"), "second".getBytes());
            Os.symlink("v2", base + "/next");
            Os.rename(base + "/next", base + "/current");
            return new String(Files.readAllBytes(dir.resolve("data"))) + " "
                    + Files.exists(dir.resolve("v1/lib/data"));
        });
        step("dangling", () -> {
            Os.symlink("nothing", base + "/lost");
            return Files.exists(dir.resolve("lost")) + " "
                    + Files.exists(dir.resolve("lost"), LinkOption.NOFOLLOW_LINKS);
        });
        step("again", () -> {
            try {
                Os.symlink("v1", base + "/current");
                return "made";
            } catch (ErrnoException e) {
                return OsConstants.errnoName(e.errno);
            }
        });
        step("circle", () -> {
            Os.symlink("b", base + "/a");
            Os.symlink("a", base + "/b");
            try {
                Os.stat(base + "/a");
                return "found";
            } catch (ErrnoException e) {
                return OsConstants.errnoName(e.errno);
            }
        });
        step("shared storage", () -> {
            File shared = getExternalFilesDir(null);
            try {
                Os.symlink("x", new File(shared, "link").getPath());
                return "made";
            } catch (ErrnoException e) {
                return OsConstants.errnoName(e.errno);
            }
        });
        step("delete", () -> {
            boolean gone = new File(base, "current").delete();
            return gone + " " + new File(base, "v2/lib/data").exists();
        });
    }

    static String walk(Path dir, FileVisitOption... options) throws IOException {
        try (Stream<Path> s = Files.walk(dir, options)) {
            List<String> names = s.map(p -> dir.relativize(p).toString())
                    .filter(n -> !n.isEmpty()).sorted().collect(Collectors.toList());
            return String.join(" ", names);
        }
    }
}
