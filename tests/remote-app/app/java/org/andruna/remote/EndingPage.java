package org.andruna.remote;

import android.app.Activity;
import android.content.Intent;
import android.content.SharedPreferences;
import android.os.Bundle;

/**
 * Ends its process while it is created, the first {@code ends} times, or
 * each time after it started itself {@code anew}.
 */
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
        if (getIntent().getBooleanExtra("anew", false)) {
            startActivity(new Intent(getIntent()).addFlags(
                    Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK));
            Runtime.getRuntime().exit(0);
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
