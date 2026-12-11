package org.andruna.grantclient;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;

/**
 * The activity below it ({@link ShowActivity}) keeps its addresses while it
 * is stopped and when its instance was released. Once that one ended, this
 * one has the photo it was passed and the one it got as a result, and not
 * the package. Once it ends too, the app has none ({@link LastActivity},
 * which is passed no grant). It shows no window.
 */
public class SecondActivity extends Activity {
    private final Handler mHandler = new Handler(Looper.getMainLooper());
    private Uri mPackage;
    private Uri mPassed;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setVisible(false);
        mPackage = getIntent().getParcelableExtra("package");
        mPassed = getIntent().getParcelableExtra("passed");
        mHandler.postDelayed(this::release, 2000);
    }

    private void release() {
        Reach.say("stopped package " + Reach.read(this, mPackage));
        Reach.say("released " + ShowActivity.sShown.releaseInstance());
        mHandler.postDelayed(() -> {
            Reach.say("released package " + Reach.read(this, mPackage));
            startActivityForResult(new Intent(this, ResultActivity.class)
                    .putExtra("passed", mPassed), 1);
        }, 500);
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        ShowActivity.sShown.finish();
        mHandler.postDelayed(() -> {
            Uri photo = getIntent().getClipData().getItemAt(0).getUri();
            Reach.say("second photo " + Reach.read(this, photo));
            Reach.say("second package " + Reach.read(this, mPackage));
            Reach.say("second result " + Reach.read(this, data.getData()));
            startActivity(new Intent(this, LastActivity.class).putExtra("photo", photo)
                    .putExtra("passed", mPassed));
            finish();
        }, 2000);
    }
}
