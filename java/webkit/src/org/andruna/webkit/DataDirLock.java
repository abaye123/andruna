/*
 * One process of an app at a time uses a WebView data directory (ADR 0262).
 */
package org.andruna.webkit;

import android.app.ActivityThread;
import android.app.Application;
import android.content.Context;
import android.os.Build;
import android.os.Process;
import android.os.SystemClock;
import android.util.Log;

import java.io.File;
import java.io.IOException;
import java.io.RandomAccessFile;
import java.nio.channels.FileLock;

/**
 * The lock on the app's WebView data directory that Android's WebView takes
 * when a process first uses it, and holds until the process ends. Another
 * process of the app gets Android's exception, or only a message in the log
 * when the app targets an API below 28, as on Android.
 *
 * <p>Each suffix ({@code WebView.setDataDirectorySuffix}) has a directory, a
 * lock and a browser profile of its own.
 */
final class DataDirLock {
    private static final String FILE = "webview_data.lock";
    private static final int TRIES = 16;
    private static final long TRY_AGAIN_MS = 100;

    /** Open, and with it locked, as long as the process runs. */
    private static RandomAccessFile sFile;
    private static FileLock sLock;

    private DataDirLock() {}

    static synchronized void take(String suffix) {
        if (sLock != null) return;
        Application app = ActivityThread.currentApplication();
        if (app == null) return;
        File path = new File(app.getDir(suffix != null ? "webview_" + suffix : "webview",
                Context.MODE_PRIVATE), FILE);
        RandomAccessFile file = null;
        try {
            file = new RandomAccessFile(path, "rw");
            for (int i = 1; ; i++) {
                sLock = file.getChannel().tryLock();
                if (sLock != null) {
                    sFile = file;
                    file.setLength(0);
                    file.writeInt(Process.myPid());
                    file.writeUTF(Application.getProcessName());
                    return;
                }
                if (i == TRIES) break;
                SystemClock.sleep(TRY_AGAIN_MS);
            }
        } catch (IOException e) {
            // A full or broken disk is no second process: the WebView works
            // without the lock.
            Log.w(HostBridge.TAG, "cannot lock " + path, e);
            return;
        }
        String why = "Using WebView from more than one process at once with the same data"
                + " directory is not supported. https://crbug.com/558377 : Current process "
                + Application.getProcessName() + " (pid " + Process.myPid() + "), lock owner "
                + owner(file);
        try {
            file.close();
        } catch (IOException e) {
            // Only read from.
        }
        if (app.getApplicationInfo().targetSdkVersion >= Build.VERSION_CODES.P) {
            throw new RuntimeException(why);
        }
        Log.w(HostBridge.TAG, why);
    }

    private static String owner(RandomAccessFile file) {
        try {
            file.seek(0);
            int pid = file.readInt();
            return file.readUTF() + " (pid " + pid + ")";
        } catch (IOException e) {
            return "unknown";
        }
    }
}
