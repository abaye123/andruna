package org.andruna.grantowner;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.ClipData;
import android.content.ComponentName;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.net.Uri;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.provider.MediaStore;
import android.provider.Settings;
import android.util.Log;

import java.io.File;
import java.io.FileOutputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.concurrent.TimeUnit;

/**
 * Shares files of this app with org.andruna.grantclient, another app with
 * another certificate, for crates/andruna-sysd/tests/uri_grants.rs: with
 * Context.grantUriPermission, with intents that start its service and its
 * activity, as a file shared, a picture to be taken into EXTRA_OUTPUT and a
 * package to install. The client says what it can reach ({@code ask}).
 * Each check is logged as a warning: "grant-owner: ok ..." or
 * "grant-owner: FAILED ...".
 */
public class MainActivity extends Activity {
    static final String CLIENT = "org.andruna.grantclient";
    static final String FILES = "content://org.andruna.grantowner.files/";
    static final Uri PHOTO = Uri.parse(FILES + "photos/one.jpg");
    static final Uri OTHER = Uri.parse(FILES + "photos/two.jpg");
    static final Uri PASSED = Uri.parse(FILES + "photos/three.jpg");
    static final Uri OUTPUT = Uri.parse(FILES + "camera/new.jpg");
    static final Uri APK = Uri.parse(FILES + "apk/update.apk");
    static final Uri KEPT = Uri.parse(FILES + "kept/list.txt");
    static final int READ = Intent.FLAG_GRANT_READ_URI_PERMISSION;
    static final int WRITE = Intent.FLAG_GRANT_WRITE_URI_PERMISSION;

    private Context mApp;
    private IBinder mClient;

    static void check(String what, Object got, Object want) {
        Log.w("GrantOwner", "grant-owner: " + (want.equals(got) ? "ok " + what
                : "FAILED " + what + ": " + got + ", not " + want));
    }

    /** What the client answers to {@code op} about {@code uri}. */
    private String ask(String op, Uri uri, int arg) {
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            data.writeString(op);
            data.writeString(uri != null ? uri.toString() : "");
            data.writeInt(arg);
            mClient.transact(IBinder.FIRST_CALL_TRANSACTION, data, reply, 0);
            return reply.readString();
        } catch (Exception e) {
            return e.toString();
        } finally {
            data.recycle();
            reply.recycle();
        }
    }

    private File write(String path, String text) throws Exception {
        File f = new File(mApp.getFilesDir(), path);
        f.getParentFile().mkdirs();
        try (FileOutputStream o = new FileOutputStream(f)) {
            o.write(text.getBytes(StandardCharsets.UTF_8));
        }
        return f;
    }

    private String thrown(Runnable r) {
        try {
            r.run();
            return "nothing";
        } catch (RuntimeException e) {
            return e.getClass().getSimpleName();
        }
    }

    private Intent service(String name) {
        return new Intent("org.andruna." + name)
                .setComponent(new ComponentName(CLIENT, CLIENT + ".CheckService"));
    }

    private void grants() throws Exception {
        check("nothing granted", ask("read", PHOTO, 0), "denied");
        mApp.grantUriPermission(CLIENT, PHOTO, READ);
        check("granted to read", ask("read", PHOTO, 0), "one.jpg:one");
        check("not to write", ask("write", PHOTO, 0), "denied");
        check("not another address", ask("read", OTHER, 0), "denied");
        check("checkUriPermission read", ask("check", PHOTO, READ), "0");
        check("checkUriPermission write", ask("check", PHOTO, WRITE), "-1");
        check("checkUriPermission other", ask("check", OTHER, READ), "-1");
        mApp.revokeUriPermission(PHOTO, READ);
        check("revoked", ask("read", PHOTO, 0), "denied");

        mApp.grantUriPermission(CLIENT, Uri.parse(FILES + "photos"),
                READ | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION);
        check("below a prefix", ask("read", OTHER, 0), "two.jpg:two");
        check("outside the prefix", ask("read", APK, 0), "denied");
        mApp.revokeUriPermission(CLIENT, Uri.parse(FILES + "photos"), READ);
        check("prefix revoked", ask("read", OTHER, 0), "denied");

        // Who may grant what.
        Uri open = Uri.parse("content://org.andruna.grantowner.patterns/open/a.txt");
        Uri closed = Uri.parse("content://org.andruna.grantowner.patterns/closed/a.txt");
        check("a path that may be granted",
                thrown(() -> mApp.grantUriPermission(CLIENT, open, READ)), "nothing");
        check("its file", ask("read", open, 0), "a.txt:open");
        check("a path that may not",
                thrown(() -> mApp.grantUriPermission(CLIENT, closed, READ)),
                "SecurityException");
        check("not by somebody without access", ask("grant", PHOTO, READ),
                "SecurityException");

        // An exported provider under a signature permission of this app.
        Uri guarded = Uri.parse("content://org.andruna.grantowner.guarded/open/a.txt");
        check("a signature permission", ask("read", guarded, 0), "denied");
        mApp.grantUriPermission(CLIENT, guarded, READ);
        check("but granted", ask("read", guarded, 0), "a.txt:open");
        mApp.revokeUriPermission(guarded, READ);

        // An item of the media store, which belongs to this app.
        ContentValues v = new ContentValues();
        v.put(MediaStore.MediaColumns.DISPLAY_NAME, "shared.jpg");
        v.put(MediaStore.MediaColumns.MIME_TYPE, "image/jpeg");
        Uri media = mApp.getContentResolver().insert(
                MediaStore.Images.Media.EXTERNAL_CONTENT_URI, v);
        try (OutputStream o = mApp.getContentResolver().openOutputStream(media)) {
            o.write("media".getBytes(StandardCharsets.UTF_8));
        }
        check("a media item is its app's", ask("read", media, 0).endsWith(":media"), false);
        mApp.grantUriPermission(CLIENT, media, READ);
        check("a media item granted", ask("read", media, 0).endsWith(":media"), true);
        check("not to write", ask("write", media, 0).equals("written"), false);
        mApp.revokeUriPermission(media, READ);
        check("a media item revoked", ask("read", media, 0).endsWith(":media"), false);

        // Persistable.
        check("not persistable", ask("take", PHOTO, READ), "SecurityException");
        mApp.grantUriPermission(CLIENT, KEPT,
                READ | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        check("taken", ask("take", KEPT, READ), "1");
    }

    /** Data that is no file: pipes between the two apps (ADR 0260). */
    private void pipes() throws Exception {
        for (int n : new int[] {0, 1, 300_000}) {
            Uri u = Uri.parse(FILES + "stream/" + n);
            mApp.grantUriPermission(CLIENT, u, READ | WRITE);
            check("streamed " + n, ask("read", u, 0).equals(n + ":" + FilesProvider.text(n)),
                    true);
            check("written into a pipe", ask("write", u, 0), "written");
            check("and received", FilesProvider.sReceived.poll(10, TimeUnit.SECONDS),
                    "from the client");
        }
        // A reader that closes early ends the writer, of more than the
        // buffers on the way hold (about 320 KiB): less may all be written.
        Uri endless = Uri.parse(FILES + "stream/3000000");
        mApp.grantUriPermission(CLIENT, endless, READ);
        check("a part of a stream", ask("part", endless, 5), "abcde");
        String end = FilesProvider.sReceived.poll(10, TimeUnit.SECONDS);
        check("the writer is told", end != null && end.contains("EPIPE"), true);
        Uri broken = Uri.parse(FILES + "broken/10");
        mApp.grantUriPermission(CLIENT, broken, READ);
        check("a source that breaks", ask("reliable", broken, 0), "10 Remote error: the source broke");
    }

    private void services() throws Exception {
        // A file shared: ACTION_SEND's clip data.
        Intent send = service("SEND").setType("image/jpeg").addFlags(READ);
        send.setClipData(ClipData.newRawUri(null, PHOTO));
        mApp.startService(send);
        int first = Integer.parseInt(ask("started", null, 1));
        check("shared with a service", ask("read", PHOTO, 0), "one.jpg:one");
        // A picture taken: the other app writes into EXTRA_OUTPUT.
        Intent take = service("CAPTURE").putExtra(MediaStore.EXTRA_OUTPUT, OUTPUT)
                .addFlags(READ | WRITE);
        take.setClipData(ClipData.newRawUri(null, OUTPUT));
        mApp.startService(take);
        int second = Integer.parseInt(ask("started", null, 2));
        check("a picture is written", ask("write", OUTPUT, 0), "written");
        check("and is here", new String(Files.readAllBytes(
                new File(mApp.getFilesDir(), "camera/new.jpg").toPath()),
                StandardCharsets.UTF_8), "from the client");
        // The first start is done; the service lives on with the second.
        ask("stop", null, first);
        check("ended with its start", ask("read", PHOTO, 0), "denied");
        check("the other start's stays", ask("read", OUTPUT, 0), "new.jpg:from the client");
        ask("stop", null, second);
        check("ended with the service", ask("read", OUTPUT, 0), "denied");
        // An intent whose address this app cannot reach.
        Intent foreign = service("SEND").addFlags(READ);
        foreign.setData(Uri.parse("content://org.andruna.grantclient.none/x"));
        check("an unknown provider is ignored",
                thrown(() -> mApp.startService(foreign)), "nothing");
        ask("stop", null, Integer.parseInt(ask("started", null, 3)));
    }

    private void run() {
        try {
            write("photos/one.jpg", "one");
            write("photos/two.jpg", "two");
            write("photos/three.jpg", "three");
            write("camera/new.jpg", "");
            write("apk/update.apk", "PK package");
            write("kept/list.txt", "kept");
            write("open/a.txt", "open");
            write("closed/a.txt", "closed");
            grants();
            services();
            // A package to install, and a photo, for its activity.
            Intent view = new Intent(Intent.ACTION_VIEW)
                    .setDataAndType(APK, "application/vnd.android.package-archive")
                    .setComponent(new ComponentName(CLIENT, CLIENT + ".ShowActivity"))
                    .addFlags(READ);
            ClipData clip = ClipData.newRawUri(null, PHOTO);
            clip.addItem(new ClipData.Item(PASSED));
            clip.addItem(new ClipData.Item(OTHER));
            view.setClipData(clip);
            PendingIntent.getActivity(mApp, 1, view, PendingIntent.FLAG_IMMUTABLE).send();
            // Before the activity is launched: it must not get this one.
            mApp.revokeUriPermission(OTHER, READ);
            pipes();
            Log.w("GrantOwner", "grant-owner: done");
        } catch (Exception e) {
            Log.w("GrantOwner", "grant-owner: FAILED " + e, e);
        }
    }

    /**
     * Accesses Android gives on a settings page that Andruna does not have:
     * requested, not held, and nothing opens.
     */
    private void specialAccess() {
        check("no overlays", Settings.canDrawOverlays(this), false);
        check("no writing of settings", Settings.System.canWrite(this), false);
        for (String p : new String[] {"android.permission.SYSTEM_ALERT_WINDOW",
                "android.permission.WRITE_SETTINGS"}) {
            check(p + " is not held", checkSelfPermission(p), -1);
        }
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mApp = getApplicationContext();
        specialAccess();
        mApp.bindService(service("BIND"), new ServiceConnection() {
            @Override
            public void onServiceConnected(ComponentName name, IBinder service) {
                if (mClient == null) {
                    mClient = service;
                    new Thread(MainActivity.this::run, "grants").start();
                }
            }

            @Override
            public void onServiceDisconnected(ComponentName name) {
            }
        }, Context.BIND_AUTO_CREATE);
        finish();
    }
}
