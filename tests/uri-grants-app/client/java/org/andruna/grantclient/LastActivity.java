package org.andruna.grantclient;

import android.app.Activity;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;

/** Reads the photos after the activities that had them ended. No window. */
public class LastActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setVisible(false);
        Uri photo = getIntent().getParcelableExtra("photo");
        Uri passed = getIntent().getParcelableExtra("passed");
        new Handler(Looper.getMainLooper()).postDelayed(() -> {
            Reach.say("after both " + Reach.read(this, photo));
            Reach.say("after the result " + Reach.read(this, passed));
        }, 2000);
    }
}
