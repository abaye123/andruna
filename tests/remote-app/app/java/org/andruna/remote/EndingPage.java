package org.andruna.remote;

import android.app.Activity;
import android.content.SharedPreferences;
import android.os.Bundle;

/** Ends its process while it is created, the first {@code ends} times. */
public class EndingPage extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        SharedPreferences p = getSharedPreferences("ending", MODE_PRIVATE);
        int times = p.getInt("times", 0) + 1;
        p.edit().putInt("times", times).commit();
        App.report("ending created " + times);
        if (getIntent().getBooleanExtra("throws", false)) {
            throw new IllegalStateException("thrown by the test");
        }
        if (times <= getIntent().getIntExtra("ends", 0)) {
            Runtime.getRuntime().exit(0);
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        App.report("ending resumed");
    }
}
