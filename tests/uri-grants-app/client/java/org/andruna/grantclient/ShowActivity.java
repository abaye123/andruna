package org.andruna.grantclient;

import android.app.Activity;
import android.content.ClipData;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;

/**
 * Receives a package and photos of the owner, and passes the first photo on
 * to its next activity, as apps that receive a shared file do. The last
 * photo was revoked before this activity was launched. It stays below the
 * next one, which ends it.
 */
public class ShowActivity extends Activity {
    static ShowActivity sShown;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setVisible(false);
        sShown = this;
        Intent i = getIntent();
        ClipData clip = i.getClipData();
        Uri photo = clip.getItemAt(0).getUri();
        Reach.say("activity package " + Reach.read(this, i.getData()));
        Reach.say("activity photo " + Reach.read(this, photo));
        Reach.say("activity revoked " + Reach.read(this, clip.getItemAt(2).getUri()));
        Intent next = new Intent(this, SecondActivity.class)
                .putExtra("package", i.getData())
                .putExtra("passed", clip.getItemAt(1).getUri())
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        next.setClipData(ClipData.newRawUri(null, photo));
        startActivity(next);
    }
}
