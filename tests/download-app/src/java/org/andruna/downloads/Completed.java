package org.andruna.downloads;

import android.app.DownloadManager;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.util.Log;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardOpenOption;
import java.util.List;

/** Writes down each ACTION_DOWNLOAD_COMPLETE, also one that starts the app. */
public class Completed extends BroadcastReceiver {
    private static File file(Context c) {
        return new File(c.getFilesDir(), "completed.txt");
    }

    @Override
    public void onReceive(Context context, Intent intent) {
        long id = intent.getLongExtra(DownloadManager.EXTRA_DOWNLOAD_ID, -1);
        try {
            Files.write(file(context).toPath(), (id + "\n").getBytes(StandardCharsets.UTF_8),
                    StandardOpenOption.CREATE, StandardOpenOption.APPEND);
        } catch (IOException e) {
            Log.w("Downloads", "downloads: failed to write a completion: " + e);
        }
    }

    /** How many broadcasts came for download {@code id}, in all runs. */
    static int count(Context c, long id) throws IOException {
        if (!file(c).exists()) {
            return 0;
        }
        List<String> lines = Files.readAllLines(file(c).toPath());
        int n = 0;
        for (String l : lines) {
            n += l.equals(Long.toString(id)) ? 1 : 0;
        }
        return n;
    }
}
