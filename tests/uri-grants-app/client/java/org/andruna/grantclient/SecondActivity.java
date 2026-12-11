package org.andruna.grantclient;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;

/**
 * Has the photo after the activity that received it ended, and not the
 * package, which it was not passed. Once it ends too, the app has neither
 * ({@link LastActivity}, which is passed no grant).
 * It shows no window.
 */
public class SecondActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setVisible(false);
        Context app = getApplicationContext();
        Uri photo = getIntent().getClipData().getItemAt(0).getUri();
        Uri pack = getIntent().getParcelableExtra("package");
        Handler h = new Handler(Looper.getMainLooper());
        h.postDelayed(() -> {
            Reach.say("second photo " + Reach.read(app, photo));
            Reach.say("second package " + Reach.read(app, pack));
            startActivity(new Intent(this, LastActivity.class).putExtra("photo", photo));
            finish();
        }, 2000);
    }
}
