package org.andruna.grantclient;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;

/** Gives the address it was started with to the activity that started it, as its result. */
public class ResultActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        Uri passed = getIntent().getParcelableExtra("passed");
        setResult(RESULT_OK, new Intent().setData(passed)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION));
        finish();
    }
}
