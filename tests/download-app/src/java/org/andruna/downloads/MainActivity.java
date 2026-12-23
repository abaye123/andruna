package org.andruna.downloads;

import android.app.Activity;
import android.app.DownloadManager;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Environment;
import android.os.ParcelFileDescriptor;
import android.util.Log;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.HashMap;
import java.util.Map;

/**
 * Downloads with DownloadManager from the test's HTTP server and installs
 * what it downloaded (ADR 0220), for crates/andruna-sysd/tests/download_app.rs.
 * The server's address is in server.txt of the app's external files
 * directory, which the test writes. Each line starts with "downloads: ";
 * "ready" ends the run.
 *
 * <ol>
 * <li>A download with VISIBILITY_HIDDEN, which needs a permission this app
 * does not have: refused.</li>
 * <li>Three downloads: "files" (a redirect to target-2.apk, into the app's
 * external files directory, with a title and a header), "missing" (404)
 * and "cache" (target-2.apk into the provider's own cache).</li>
 * <li>For each ACTION_DOWNLOAD_COMPLETE: the query's status, reason, bytes,
 * total, media type and local URI; for "files" also the opened file's
 * size and getMimeTypeForDownloadedFile.</li>
 * <li>remove() of "missing", which is gone from queries after.</li>
 * <li>ACTION_INSTALL_PACKAGE of "cache" with getUriForDownloadedFile (a
 * content://downloads address), for a result.</li>
 * </ol>
 *
 * With "resume" in the second line of server.txt, {@link Resume} runs in
 * place of that.
 */
public class MainActivity extends Activity {
    static final String TARGET = "org.andruna.installtarget";
    /** Intent.EXTRA_INSTALL_RESULT, which the SDK hides. */
    static final String INSTALL_RESULT = "android.intent.extra.INSTALL_RESULT";

    private DownloadManager mDm;
    private final Map<Long, String> mNames = new HashMap<>();
    private int mDone;

    static void say(String s) {
        Log.w("Downloads", "downloads: " + s);
    }

    private final BroadcastReceiver mComplete = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            long id = intent.getLongExtra(DownloadManager.EXTRA_DOWNLOAD_ID, -1);
            String name = mNames.get(id);
            if (name == null) {
                say("complete unknown " + id);
                return;
            }
            report(name, id);
            if (++mDone == mNames.size()) {
                finishRun();
            }
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        if (savedInstanceState != null) {
            return;
        }
        mDm = getSystemService(DownloadManager.class);
        String server;
        try {
            File f = new File(getExternalFilesDir(null), "server.txt");
            server = new String(Files.readAllBytes(f.toPath()), StandardCharsets.UTF_8).trim();
        } catch (Exception e) {
            say("failed no server: " + e);
            return;
        }
        if (server.endsWith("resume")) {
            new Resume(this, mDm, server.split("\\s+")[0]).start();
            return;
        }
        registerReceiver(mComplete, new IntentFilter(DownloadManager.ACTION_DOWNLOAD_COMPLETE),
                Context.RECEIVER_EXPORTED);
        try {
            mDm.enqueue(new DownloadManager.Request(Uri.parse(server + "/target-2.apk"))
                    .setNotificationVisibility(
                            DownloadManager.Request.VISIBILITY_HIDDEN));
            say("hidden allowed");
        } catch (SecurityException e) {
            say("hidden refused");
        }
        long files = mDm.enqueue(new DownloadManager.Request(Uri.parse(server + "/redirect"))
                .setTitle("Target")
                .setDescription("The install target")
                .addRequestHeader("X-Andruna-Test", "files")
                .setNotificationVisibility(
                        DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED)
                .setDestinationInExternalFilesDir(this, Environment.DIRECTORY_DOWNLOADS,
                        "target.apk"));
        mNames.put(files, "files");
        long missing = mDm.enqueue(new DownloadManager.Request(Uri.parse(server + "/missing")));
        mNames.put(missing, "missing");
        long cache = mDm.enqueue(new DownloadManager.Request(Uri.parse(server + "/target-2.apk")));
        mNames.put(cache, "cache");
        say("enqueued " + mNames.size());
    }

    private Cursor row(long id) {
        return mDm.query(new DownloadManager.Query().setFilterById(id));
    }

    /** What the query says of download {@code id}. */
    private void report(String name, long id) {
        try (Cursor c = row(id)) {
            if (c == null || !c.moveToFirst()) {
                say("failed no row for " + name);
                return;
            }
            int status = c.getInt(c.getColumnIndexOrThrow(DownloadManager.COLUMN_STATUS));
            int reason = c.getInt(c.getColumnIndexOrThrow(DownloadManager.COLUMN_REASON));
            long bytes = c.getLong(
                    c.getColumnIndexOrThrow(DownloadManager.COLUMN_BYTES_DOWNLOADED_SO_FAR));
            long total = c.getLong(c.getColumnIndexOrThrow(DownloadManager.COLUMN_TOTAL_SIZE_BYTES));
            String mime = c.getString(c.getColumnIndexOrThrow(DownloadManager.COLUMN_MEDIA_TYPE));
            String local = c.getString(c.getColumnIndexOrThrow(DownloadManager.COLUMN_LOCAL_URI));
            String title = c.getString(c.getColumnIndexOrThrow(DownloadManager.COLUMN_TITLE));
            say("complete " + name + " status=" + status + " reason=" + reason + " bytes="
                    + bytes + " total=" + total + " mime=" + mime + " title=" + title);
            say("local " + name + " " + local);
            if (name.equals("files")) {
                long size;
                try (ParcelFileDescriptor pfd = mDm.openDownloadedFile(id)) {
                    size = pfd.getStatSize();
                }
                File onDisk = new File(getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS),
                        "target.apk");
                say("opened " + name + " " + size + " file=" + onDisk.length()
                        + " type=" + mDm.getMimeTypeForDownloadedFile(id));
            }
        } catch (Exception e) {
            say("failed report " + name + ": " + e);
        }
    }

    private long idOf(String name) {
        for (Map.Entry<Long, String> e : mNames.entrySet()) {
            if (e.getValue().equals(name)) {
                return e.getKey();
            }
        }
        return -1;
    }

    private void finishRun() {
        long missing = idOf("missing");
        int removed = mDm.remove(missing);
        try (Cursor c = row(missing)) {
            say("removed " + removed + " left=" + (c != null ? c.getCount() : -1));
        }
        long cache = idOf("cache");
        Uri uri = mDm.getUriForDownloadedFile(cache);
        say("uri " + uri);
        if (uri == null) {
            say("ready");
            return;
        }
        startActivityForResult(new Intent(Intent.ACTION_INSTALL_PACKAGE, uri)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                .putExtra(Intent.EXTRA_RETURN_RESULT, true), 1);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        int result = data != null ? data.getIntExtra(INSTALL_RESULT, 0) : 0;
        say("result " + requestCode + " " + resultCode + " " + result + " " + version());
        say("ready");
    }

    /** The installed version code of the target, or -1. */
    private long version() {
        try {
            PackageInfo pi = getPackageManager().getPackageInfo(TARGET, 0);
            return pi.getLongVersionCode();
        } catch (PackageManager.NameNotFoundException e) {
            return -1;
        }
    }
}
