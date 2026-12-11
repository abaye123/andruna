package org.andruna.grantclient;

import android.app.Activity;
import android.content.ContentProviderClient;
import android.content.Context;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.RemoteException;

/**
 * Started after the owner's process ended: its persisted grant still holds,
 * and reading through it starts the owner's process. It goes on using the
 * owner's provider for longer than an idle process lives, then releases it.
 */
public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        Context app = getApplicationContext();
        new Thread(() -> {
            String files = "content://org.andruna.grantowner.files/";
            Reach.say("later kept "
                    + Reach.read(app, Uri.parse(files + "kept/list.txt")));
            Reach.say("later photo "
                    + Reach.read(app, Uri.parse(files + "photos/one.jpg")));
            hold(app, Uri.parse(files + "kept/list.txt"));
        }, "later").start();
    }

    private static void hold(Context c, Uri uri) {
        try (ContentProviderClient p =
                c.getContentResolver().acquireUnstableContentProviderClient(uri)) {
            Reach.say("later holds");
            Thread.sleep(40_000);
            try (Cursor q = p.query(uri, null, null, null, null)) {
                Reach.say("later still " + (q.moveToFirst() ? q.getString(0) : "no row"));
            }
        } catch (RemoteException | InterruptedException e) {
            Reach.say("later " + e);
        }
        Reach.say("later released");
    }
}
