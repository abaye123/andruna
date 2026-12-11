package org.andruna.notify;

import android.app.Activity;
import android.os.Bundle;

/** The activity the notification's content intent and an action open. */
public class ThreadActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (getIntent().hasExtra("by")) {
            MainActivity.step("thread " + getIntent().getStringExtra("by"));
        }
        finish();
    }
}
