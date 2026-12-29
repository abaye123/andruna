package org.andruna.mediaviewer;

import android.app.Activity;
import android.app.PendingIntent;
import android.app.RecoverableSecurityException;
import android.content.ContentProviderOperation;
import android.content.ContentProviderResult;
import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.ContentValues;
import android.content.Intent;
import android.content.OperationApplicationException;
import android.content.SharedPreferences;
import android.database.ContentObserver;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.HandlerThread;
import android.provider.MediaStore;
import android.util.Log;
import android.util.Size;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.SynchronousQueue;
import java.util.concurrent.TimeUnit;

/**
 * Says what it reaches of its own and of org.andruna.mediaowner's files,
 * through the media store and by path. The test starts it again after each
 * change of its permissions and compares.
 */
public class MainActivity extends Activity {
    private static final Uri IMAGES = MediaStore.Images.Media.EXTERNAL_CONTENT_URI;
    private static final Uri FILES = MediaStore.Files.getContentUri("external");
    private final SynchronousQueue<Integer> mResults = new SynchronousQueue<>();
    private ContentResolver mResolver;

    private static void say(String s) {
        Log.w("test", "media-viewer: " + s);
    }

    private interface Try {
        Object run() throws Exception;
    }

    private static void say(String what, Try t) {
        String s;
        try {
            s = String.valueOf(t.run());
        } catch (Exception e) {
            String m = String.valueOf(e.getMessage());
            s = e.getClass().getSimpleName() + (m.contains("EACCES") ? " EACCES"
                    : m.contains("ENOENT") ? " ENOENT" : "");
        }
        say(what + ": " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mResolver = getContentResolver();
        new Thread(() -> {
            try {
                look();
            } catch (Throwable t) {
                say("FAILED " + Log.getStackTraceString(t).replace('\n', '|'));
            }
            say("done");
        }, "viewer").start();
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        new Thread(() -> {
            try {
                mResults.offer(result, 10, TimeUnit.SECONDS);
            } catch (InterruptedException e) {
                // Nobody waits.
            }
        }).start();
    }

    private String names(Uri uri) {
        StringBuilder b = new StringBuilder();
        try (Cursor c = mResolver.query(uri, new String[] {"_display_name"}, null, null,
                "_display_name ASC")) {
            while (c.moveToNext()) {
                b.append(b.length() > 0 ? "," : "").append(c.getString(0));
            }
        }
        return b.toString();
    }

    /** The address and the path of the picture {@code name}, kept for later runs. */
    private String[] find(String name) {
        SharedPreferences kept = getSharedPreferences("kept", MODE_PRIVATE);
        try (Cursor c = mResolver.query(IMAGES, new String[] {"_id", "_data"},
                "_display_name = ? AND (width > 0 OR width IS NULL)", new String[] {name},
                null)) {
            if (c.moveToNext()) {
                kept.edit().putString(name, ContentUris.withAppendedId(IMAGES, c.getLong(0))
                        + "|" + c.getString(1)).commit();
            }
        }
        String s = kept.getString(name, null);
        return s != null ? s.split("\\|") : null;
    }

    private static String head(InputStream in) throws Exception {
        try (InputStream i = in) {
            byte[] b = new byte[4];
            int n = i.read(b);
            if (n >= 2 && b[0] == (byte) 0xFF && b[1] == (byte) 0xD8) {
                return "jpeg";
            }
            return new String(b, 0, Math.max(n, 0));
        }
    }

    /** Whether the picture says where it was taken (the test put it there). */
    private static boolean place(InputStream in) throws Exception {
        try (InputStream i = in) {
            return new String(i.readAllBytes(), "ISO-8859-1").contains("31.7767N");
        }
    }

    private Object writeTo(Uri uri) throws Exception {
        try (OutputStream o = mResolver.openOutputStream(uri, "wa")) {
            o.write(0);
            return "written";
        } catch (RecoverableSecurityException e) {
            return "ask, " + (e.getUserAction().getActionIntent() != null);
        }
    }

    private int request(PendingIntent p) throws Exception {
        startIntentSenderForResult(p.getIntentSender(), 7, null, 0, 0, 0);
        Integer r = mResults.poll(60, TimeUnit.SECONDS);
        return r != null ? r : -99;
    }

    /** The names in Pictures/Batch and a column, as {@code args} choose them. */
    private String batch(String column, String selection, Bundle args) {
        Bundle a = args != null ? args : new Bundle();
        a.putString(ContentResolver.QUERY_ARG_SQL_SELECTION, "relative_path = 'Pictures/Batch/'"
                + (selection != null ? " AND (" + selection + ")" : ""));
        a.putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, "_display_name");
        StringBuilder b = new StringBuilder();
        try (Cursor c = mResolver.query(IMAGES, new String[] {"_display_name", column}, a, null)) {
            while (c.moveToNext()) {
                b.append(b.length() > 0 ? "," : "").append(c.getString(0)).append('=')
                        .append(c.getString(1));
            }
        }
        return b.toString();
    }

    /** What to delete: the pictures of Pictures/Batch, with one more argument. */
    private static Bundle inBatch(String key, int value) {
        Bundle a = new Bundle();
        a.putString(ContentResolver.QUERY_ARG_SQL_SELECTION, "relative_path = ?");
        a.putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS,
                new String[] {"Pictures/Batch/"});
        if (key != null) {
            a.putInt(key, value);
        }
        return a;
    }

    private int set(Uri uri, String column) {
        ContentValues v = new ContentValues();
        v.put(column, 1);
        return mResolver.update(uri, v, null, null);
    }

    /** Changes to several items of its own, which are gone at the end. */
    private void changes() throws Exception {
        ArrayList<ContentProviderOperation> ops = new ArrayList<>();
        for (String name : new String[] {"b1.jpg", "b2.jpg", "b3.jpg"}) {
            ops.add(ContentProviderOperation.newInsert(IMAGES).withValue("_display_name", name)
                    .withValue("mime_type", "image/jpeg")
                    .withValue("relative_path", "Pictures/Batch").build());
        }
        // Some of the rows, and as many as it expects.
        ops.add(ContentProviderOperation.newUpdate(IMAGES).withValue("description", "x")
                .withSelection("relative_path = ? AND _display_name <> ?",
                        new String[] {"Pictures/Batch/", "b3.jpg"})
                .withExpectedCount(2).build());
        // The row that an operation before made.
        ops.add(ContentProviderOperation.newUpdate(IMAGES).withValue("description", "y")
                .withSelection("_id = ?", new String[] {""}).withSelectionBackReference(0, 2)
                .withExpectedCount(1).build());
        // One that fails, which is allowed.
        ops.add(ContentProviderOperation.newDelete(IMAGES)
                .withSelection("_display_name = ?", new String[] {"none.jpg"})
                .withExpectedCount(5).withExceptionAllowed(true).build());
        ops.add(ContentProviderOperation.newAssertQuery(IMAGES)
                .withSelection("relative_path = 'Pictures/Batch/'", null)
                .withExpectedCount(3).build());
        ContentProviderResult[] r = mResolver.applyBatch(MediaStore.AUTHORITY, ops);
        say("batch: " + r.length + " " + r[3].count + " " + r[4].count + " "
                + (r[5].exception instanceof OperationApplicationException));
        say("batch rows", () -> batch("description", null, null));
        say("batch refused", () -> mResolver.applyBatch(MediaStore.AUTHORITY, new ArrayList<>(
                List.of(ContentProviderOperation.newUpdate(IMAGES).withValue("description", "z")
                        .withSelection("_display_name = 'none.jpg'", null)
                        .withExpectedCount(1).build()))).length);

        // Written by the store: its size counts at once.
        try (OutputStream o = mResolver.openOutputStream(r[0].uri)) {
            o.write("12345".getBytes());
        }
        say("with a size", () -> batch("_size", "_size > 0", null));

        // The trash is emptied, and nothing else.
        say("trashed: " + set(r[0].uri, "is_trashed") + " " + batch("is_trashed", null, null));
        say("trash emptied: " + mResolver.delete(IMAGES, inBatch(
                MediaStore.QUERY_ARG_MATCH_TRASHED, MediaStore.MATCH_ONLY)));
        say("not trashed", () -> batch("is_trashed", null,
                inBatch(MediaStore.QUERY_ARG_MATCH_TRASHED, MediaStore.MATCH_INCLUDE)));

        // What cannot be followed deletes nothing.
        say("with a limit", () -> mResolver.delete(IMAGES, inBatch(
                ContentResolver.QUERY_ARG_LIMIT, 1)));
        for (String s : new String[] {"`no_such` = 'no_such'", "\"no_such\" = 'no_such'",
                "lower(".repeat(5000) + "1" + ")".repeat(5000), "_id IN (SELECT _id FROM files)"}) {
            say("bad selection", () -> mResolver.delete(IMAGES, s, null));
        }
        say("deep query", () -> {
            try (Cursor c = mResolver.query(IMAGES, null, "1" + "+1".repeat(9000), null, null)) {
                return c.getCount();
            }
        });

        // A pending item is deleted when it is asked for.
        set(r[1].uri, "is_pending");
        say("deleted: " + mResolver.delete(IMAGES, inBatch(null, 0)) + " " + mResolver.delete(
                IMAGES, inBatch(MediaStore.QUERY_ARG_MATCH_PENDING, MediaStore.MATCH_INCLUDE)));
        say("files left", () -> new File("/sdcard/Pictures/Batch").list().length);
    }

    private void look() throws Exception {
        if (!new File("/sdcard/Pictures/own.jpg").exists()) {
            ContentValues v = new ContentValues();
            v.put("_display_name", "own.jpg");
            v.put("mime_type", "image/jpeg");
            Uri own = mResolver.insert(IMAGES, v);
            try (OutputStream o = mResolver.openOutputStream(own)) {
                o.write("own".getBytes());
            }
            changes();
        }
        say("manager " + Environment.isExternalStorageManager());
        say("images", () -> names(IMAGES));
        say("files", () -> names(FILES));
        say("tree", () -> {
            String[] l = new File("/sdcard/Andruna").list();
            if (l == null) {
                return "none";
            }
            Arrays.sort(l);
            return String.join(",", l);
        });
        say("root lists it", () -> Arrays.asList(new File("/sdcard").list()).contains("Andruna"));
        // Paths that lead out of the tree, or into an app's data.
        for (String p : new String[] {"/sdcard/Andruna/../../data/data/org.andruna.mediaowner",
                "/sdcard/Andruna/Media owner/Android/data", "/sdcard/Andruna/Media owner/x"}) {
            if (new File(p).exists()) {
                say("FAILED " + p + " exists");
            }
        }
        say("plan by path", () -> head(new FileInputStream(
                "/sdcard/Andruna/Media owner/Download/plan.txt")));
        String[] pic = find("pic.jpg");
        String[] cam = find("cam.jpg");
        if (pic == null || cam == null) {
            say("nothing of others");
            return;
        }
        Uri uri = Uri.parse(pic[0]);
        say("pic path " + pic[1]);
        say("pic columns", () -> {
            try (Cursor c = mResolver.query(uri, new String[] {"width", "height",
                    "relative_path", "bucket_display_name", "mime_type"}, null, null, null)) {
                return c.moveToFirst() ? c.getInt(0) + "x" + c.getInt(1) + " " + c.getString(2)
                        + " " + c.getString(3) + " " + c.getString(4) : "no row";
            }
        });
        say("pic by address", () -> head(mResolver.openInputStream(uri)));
        say("pic by path", () -> head(new FileInputStream(pic[1])));
        say("place by address", () -> place(mResolver.openInputStream(uri)));
        say("place by path", () -> place(new FileInputStream(pic[1])));
        say("the original", () -> place(mResolver.openInputStream(
                MediaStore.setRequireOriginal(uri))));
        say("thumbnail", () -> mResolver.loadThumbnail(uri, new Size(20, 20), null)
                .getWidth() > 0);
        say("write by address", () -> writeTo(uri));
        say("write by path", () -> {
            new FileOutputStream(pic[1], true).close();
            return "written";
        });
        say("rename by path", () -> new File(pic[1]).renameTo(new File("/sdcard/taken.jpg")));
        boolean seen = names(IMAGES).contains("cam.jpg");
        if (Environment.isExternalStorageManager()) {
            say("delete by path", () -> new File("/sdcard/Andruna/Media owner/Download/plan.txt")
                    .delete());
            say("files then", () -> names(FILES));
            return;
        }
        if (!seen) {
            return;
        }
        List<Uri> both = List.of(uri, Uri.parse(cam[0]));
        // The test answers no, yes, yes.
        say("delete refused", () -> request(MediaStore.createDeleteRequest(mResolver, both)));
        say("images", () -> names(IMAGES));
        say("write allowed", () -> request(MediaStore.createWriteRequest(mResolver,
                List.of(uri))));
        say("write by address", () -> writeTo(uri));
        say("write another", () -> writeTo(Uri.parse(cam[0])));
        say("rename by address", () -> {
            ContentValues v = new ContentValues();
            v.put("_display_name", "renamed.jpg");
            return mResolver.update(uri, v, null, null);
        });
        say("delete allowed", () -> request(MediaStore.createDeleteRequest(mResolver,
                List.of(Uri.parse(cam[0])))));
        say("images after", () -> names(IMAGES));
        watch();
    }

    /** The test puts a file into the owner's folder, as the user would. */
    private void watch() throws Exception {
        HandlerThread t = new HandlerThread("observer");
        t.start();
        SynchronousQueue<String> told = new SynchronousQueue<>();
        ContentObserver o = new ContentObserver(new Handler(t.getLooper())) {
            @Override
            public void onChange(boolean self) {
                told.offer("");
            }
        };
        mResolver.registerContentObserver(IMAGES, true, o);
        say("watching");
        long end = System.currentTimeMillis() + 60_000;
        while (System.currentTimeMillis() < end) {
            told.poll(5, TimeUnit.SECONDS);
            if (names(IMAGES).contains("added.jpg")) {
                say("observed added.jpg");
                break;
            }
        }
        mResolver.unregisterContentObserver(o);
    }
}
