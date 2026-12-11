package org.andruna.grantclient;

import android.app.Activity;
import android.content.ClipData;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;

/**
 * Receives a package and a photo of the owner, and passes the photo on to
 * its next activity, as apps that receive a shared file do.
 */
public class ShowActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        Intent i = getIntent();
        Uri photo = i.getClipData().getItemAt(0).getUri();
        Reach.say("activity package " + Reach.read(this, i.getData()));
        Reach.say("activity photo " + Reach.read(this, photo));
        Intent next = new Intent(this, SecondActivity.class)
                .putExtra("package", i.getData())
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        next.setClipData(ClipData.newRawUri(null, photo));
        startActivity(next);
        finish();
    }
}
