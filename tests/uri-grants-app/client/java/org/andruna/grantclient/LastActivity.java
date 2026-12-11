package org.andruna.grantclient;

import android.app.Activity;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;

/** Reads the photo after the two activities that had it ended. No window. */
public class LastActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setVisible(false);
        Uri photo = getIntent().getParcelableExtra("photo");
        new Handler(Looper.getMainLooper()).postDelayed(
                () -> Reach.say("after both " + Reach.read(this, photo)), 2000);
    }
}
