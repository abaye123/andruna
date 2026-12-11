package org.andruna.grantclient;

import android.app.Activity;
import android.content.Context;
import android.net.Uri;
import android.os.Bundle;

/**
 * Started after the owner's process ended: its persisted grant still holds,
 * and reading through it starts the owner's process.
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
        }, "later").start();
        finish();
    }
}
